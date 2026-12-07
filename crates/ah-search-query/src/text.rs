// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Text terms: the operators the FTS5 store runs (words, phrases,
//! `prefix*`) and the rejection of regular expressions
//! (`specs/Hub-Synced-Session-Search.md`, "Text operators" and "Regular
//! expressions are rejected").
//!
//! `OR`, `AND`, `NOT`, `NEAR` and parentheses are not operators: the store
//! reads them as words (SDS30), and so does this language. A leading `-` is
//! the exclusion, which the parser reads before it classifies the rest here
//! (`crate::parse`, "Exclusion" in the spec).

use serde::Serialize;

use crate::ErrorCode;

/// The shortest prefix a `word*` term may have, in letters or digits: the
/// store's `MIN_PREFIX_CHARS` (`ah-local-db` `history::query`).
pub const MIN_PREFIX_CHARS: usize = 3;

/// How a text term matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextKind {
    /// A word, matched stemmed and, from 3 characters, inside words.
    Word,
    /// A quoted phrase.
    Phrase,
    /// A word prefix (`flak*`), held without the star.
    Prefix,
    /// A URL-shaped token (`https://github.com/o/r/pull/1`, see
    /// [`is_url_shaped`]): literal text, held as typed.
    Url,
}

/// Whether `term` is URL-shaped: a scheme (an ASCII letter, then ASCII
/// letters, digits, `+`, `.` or `-`; RFC 3986 §3.1,
/// <https://www.rfc-editor.org/rfc/rfc3986#section-3.1>), then `://`, then
/// at least one character, none of them a double quote. Such a term is a
/// literal free-text term, never a key: it is not split on `:` and not
/// checked for regular expressions (`specs/Hub-Synced-Session-Search.md`,
/// "URLs are text"). A term is whitespace-free outside quotes, so the rest
/// holds no whitespace either.
pub fn is_url_shaped(term: &str) -> bool {
    let Some(separator) = term.find("://") else {
        return false;
    };
    let (scheme, rest) = (&term[..separator], &term[separator + 3..]);
    let mut scheme_chars = scheme.chars();
    scheme_chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        && !rest.is_empty()
        && !rest.contains('"')
}

/// One text term.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct TextTerm {
    /// How it matches.
    pub kind: TextKind,
    /// The text: a word as typed, a phrase unquoted and unescaped, a prefix
    /// without its stars.
    pub text: String,
}

/// Why a text term is refused: its code, the operator, the operator's byte
/// offset in the term, and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextError {
    pub code: ErrorCode,
    pub operator: String,
    pub offset: usize,
    pub message: String,
}

/// The suffix every regular-expression message ends with.
const QUOTE_HINT: &str = "quote the term to search for it as text";

/// Reads one text term (free text, or a scope key's term).
pub(crate) fn classify(term: &str) -> Result<TextTerm, TextError> {
    if is_url_shaped(term) {
        return Ok(TextTerm {
            kind: TextKind::Url,
            text: term.to_string(),
        });
    }
    if let Some(body) = term.strip_prefix('"') {
        return phrase(body);
    }
    if let Some((operator, offset)) = detect_regex(term) {
        return Err(TextError {
            code: ErrorCode::RegexUnsupported,
            message: format!("Regular expressions are not supported ({operator}); {QUOTE_HINT}"),
            operator,
            offset,
        });
    }
    if let Some(offset) = term.find('"') {
        return Err(TextError {
            code: ErrorCode::InvalidValue,
            operator: "\"".to_string(),
            offset,
            message: "Quote a phrase as a whole: \"…\"".to_string(),
        });
    }
    if term.ends_with('*') {
        let stem = term.trim_end_matches('*');
        let letters = stem.chars().filter(|c| c.is_alphanumeric()).count();
        if letters >= MIN_PREFIX_CHARS {
            return Ok(TextTerm {
                kind: TextKind::Prefix,
                text: stem.to_string(),
            });
        }
        if letters > 0 {
            return Err(TextError {
                code: ErrorCode::PrefixTooShort,
                operator: "*".to_string(),
                offset: stem.len(),
                message: format!(
                    "A prefix search needs at least {MIN_PREFIX_CHARS} letters or digits before the *"
                ),
            });
        }
    }
    Ok(TextTerm {
        kind: TextKind::Word,
        text: term.to_string(),
    })
}

/// A phrase: `body` is the term after its opening quote. `\"` and `\\` are
/// escapes; an unclosed quote runs to the end.
fn phrase(body: &str) -> Result<TextTerm, TextError> {
    let mut text = String::new();
    let mut chars = body.char_indices();
    let mut closed_at = None;
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some((_, escaped)) => text.push(escaped),
                None => text.push('\\'),
            },
            '"' => {
                closed_at = Some(index);
                break;
            }
            _ => text.push(ch),
        }
    }
    if let Some(close) = closed_at {
        // `body` starts one byte after the term's opening quote.
        let close_offset = close + 1;
        if close + 1 < body.len() {
            return Err(TextError {
                code: ErrorCode::InvalidValue,
                operator: "\"".to_string(),
                offset: close_offset,
                message: "Unexpected text after the closing quote; quote a phrase as a whole"
                    .to_string(),
            });
        }
    }
    if text.is_empty() {
        return Err(TextError {
            code: ErrorCode::MissingValue,
            operator: "\"\"".to_string(),
            offset: 0,
            message: "An empty phrase".to_string(),
        });
    }
    Ok(TextTerm {
        kind: TextKind::Phrase,
        text,
    })
}

/// The characters whose presence inside `/…/` makes it a regular expression
/// rather than a path.
const SLASH_FORM_METACHARS: &[char] = &[
    '.', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '\\', '^', '$',
];

/// The first regular-expression construct of an unquoted term, with its
/// byte offset: the constructs of the spec's table, left to right.
pub(crate) fn detect_regex(term: &str) -> Option<(String, usize)> {
    if let Some(slash_form) = detect_slash_form(term) {
        return Some(slash_form);
    }
    let chars: Vec<(usize, char)> = term.char_indices().collect();
    let at = |index: usize| chars.get(index).map(|&(_, c)| c);
    let byte_at = |index: usize| chars.get(index).map_or(term.len(), |&(b, _)| b);
    for (index, &(offset, ch)) in chars.iter().enumerate() {
        let next = at(index + 1);
        let found = match ch {
            '.' if matches!(next, Some('*' | '+' | '?')) => {
                Some(term[offset..byte_at(index + 2)].to_string())
            }
            '\\' if matches!(next, Some('d' | 'w' | 's' | 'b' | 'D' | 'W' | 'S' | 'B')) => {
                Some(term[offset..byte_at(index + 2)].to_string())
            }
            '[' => {
                character_class(&chars, index).map(|end| term[offset..byte_at(end + 1)].to_string())
            }
            '|' => Some("|".to_string()),
            '(' if next == Some('?') => Some("(?".to_string()),
            '^' if index == 0 => Some("^".to_string()),
            '$' if index > 0 && index + 1 == chars.len() => Some("$".to_string()),
            '{' if index > 0 => {
                quantifier(&chars, index).map(|end| term[offset..byte_at(end + 1)].to_string())
            }
            _ => None,
        };
        if let Some(operator) = found {
            return Some((operator, offset));
        }
    }
    None
}

/// `/…/flags` whose inside holds a regular-expression character.
fn detect_slash_form(term: &str) -> Option<(String, usize)> {
    let rest = term.strip_prefix('/')?;
    let close = rest.rfind('/')?;
    let (inside, flags) = (&rest[..close], &rest[close + 1..]);
    let is_regex = !inside.is_empty()
        && flags.chars().all(|c| matches!(c, 'g' | 'i' | 'm' | 's' | 'u' | 'y'))
        && inside.contains(SLASH_FORM_METACHARS);
    is_regex.then(|| ("/…/".to_string(), 0))
}

/// The index of the `]` closing a character class opened at `open`: one that
/// starts with `^`, holds a range (`a-z`), or is followed by a quantifier.
fn character_class(chars: &[(usize, char)], open: usize) -> Option<usize> {
    let close = (open + 1..chars.len()).find(|&i| chars[i].1 == ']')?;
    let inside: Vec<char> = chars[open + 1..close].iter().map(|&(_, c)| c).collect();
    let negated = inside.first() == Some(&'^');
    let range = inside
        .windows(3)
        .any(|w| w[0].is_alphanumeric() && w[1] == '-' && w[2].is_alphanumeric());
    let quantified = chars.get(close + 1).is_some_and(|&(_, c)| matches!(c, '*' | '+' | '?' | '{'));
    (!inside.is_empty() && (negated || range || quantified)).then_some(close)
}

/// The index of the `}` closing a quantifier `{n}`, `{n,}` or `{n,m}` opened
/// at `open`.
fn quantifier(chars: &[(usize, char)], open: usize) -> Option<usize> {
    let mut i = open + 1;
    let digits = |i: &mut usize| {
        let start = *i;
        while chars.get(*i).is_some_and(|&(_, c)| c.is_ascii_digit()) {
            *i += 1;
        }
        *i > start
    };
    if !digits(&mut i) {
        return None;
    }
    if chars.get(i).map(|&(_, c)| c) == Some(',') {
        i += 1;
        digits(&mut i);
    }
    (chars.get(i).map(|&(_, c)| c) == Some('}')).then_some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_shaped_terms_are_exactly_scheme_colon_slash_slash_and_more() {
        for url in [
            "https://github.com/o/r/pull/1",
            "http://github.com/o/r/pull/1",
            "https://example.com/a?b=1&c=[2]#frag",
            "git+ssh://host/repo.git",
            "a://x",
        ] {
            assert!(is_url_shaped(url), "{url}");
            assert_eq!(
                classify(url),
                Ok(TextTerm {
                    kind: TextKind::Url,
                    text: url.to_string()
                }),
                "{url}"
            );
        }
        for near in [
            "https:",
            "https://",
            "https:/x",
            "1http://x",
            "ht_tp://x",
            "url:https://x",
            "-https://x",
            "?https://x",
            "https://x\"y",
            "://x",
        ] {
            assert!(!is_url_shaped(near), "{near}");
        }
    }

    fn word(text: &str) -> TextTerm {
        TextTerm {
            kind: TextKind::Word,
            text: text.to_string(),
        }
    }

    #[test]
    fn words_phrases_and_prefixes() {
        assert_eq!(classify("flaky"), Ok(word("flaky")));
        assert_eq!(
            classify(r#""flaky test""#),
            Ok(TextTerm {
                kind: TextKind::Phrase,
                text: "flaky test".into()
            })
        );
        assert_eq!(
            classify(r#""say \"hi\" \\ now""#),
            Ok(TextTerm {
                kind: TextKind::Phrase,
                text: r#"say "hi" \ now"#.into()
            })
        );
        assert_eq!(
            classify(r#""unclosed phrase"#),
            Ok(TextTerm {
                kind: TextKind::Phrase,
                text: "unclosed phrase".into()
            })
        );
        assert_eq!(
            classify("flak*"),
            Ok(TextTerm {
                kind: TextKind::Prefix,
                text: "flak".into()
            })
        );
        assert_eq!(
            classify("fla**"),
            Ok(TextTerm {
                kind: TextKind::Prefix,
                text: "fla".into()
            })
        );
        assert_eq!(
            classify("日本語*"),
            Ok(TextTerm {
                kind: TextKind::Prefix,
                text: "日本語".into()
            })
        );
    }

    #[test]
    fn boolean_words_are_literal() {
        for term in ["OR", "AND", "NOT", "NEAR", "(a", "b)", "*", "C++", "what?"] {
            assert_eq!(classify(term), Ok(word(term)), "{term}");
        }
    }

    #[test]
    fn short_prefix_is_an_error_at_the_star() {
        let error = classify("ab*").expect_err("short prefix");
        assert_eq!(error.code, ErrorCode::PrefixTooShort);
        assert_eq!((error.operator.as_str(), error.offset), ("*", 2));
        let error = classify("é*").expect_err("short prefix");
        assert_eq!(error.offset, 2);
    }

    #[test]
    fn quotes_inside_words_and_after_phrases_are_errors() {
        let error = classify(r#"foo"bar"#).expect_err("inner quote");
        assert_eq!((error.code, error.offset), (ErrorCode::InvalidValue, 3));
        let error = classify(r#""foo"bar"#).expect_err("text after phrase");
        assert_eq!((error.code, error.offset), (ErrorCode::InvalidValue, 4));
        let error = classify(r#""""#).expect_err("empty phrase");
        assert_eq!(error.code, ErrorCode::MissingValue);
        assert_eq!(
            classify("\"").expect_err("lone quote").code,
            ErrorCode::MissingValue
        );
    }

    fn regex(term: &str) -> Option<(String, usize)> {
        detect_regex(term)
    }

    #[test]
    fn regular_expressions_are_detected_with_operator_and_offset() {
        assert_eq!(regex("fix.*test"), Some((".*".into(), 3)));
        assert_eq!(regex("a.+"), Some((".+".into(), 1)));
        assert_eq!(regex("issue\\d+"), Some(("\\d".into(), 5)));
        assert_eq!(regex("[0-9]"), Some(("[0-9]".into(), 0)));
        assert_eq!(regex("x[^a]"), Some(("[^a]".into(), 1)));
        assert_eq!(regex("[abc]+"), Some(("[abc]".into(), 0)));
        assert_eq!(regex("foo|bar"), Some(("|".into(), 3)));
        assert_eq!(regex("(?i)foo"), Some(("(?".into(), 0)));
        assert_eq!(regex("^Error"), Some(("^".into(), 0)));
        assert_eq!(regex("failed$"), Some(("$".into(), 6)));
        assert_eq!(regex("a{3}"), Some(("{3}".into(), 1)));
        assert_eq!(regex("a{2,}"), Some(("{2,}".into(), 1)));
        assert_eq!(regex("a{2,5}"), Some(("{2,5}".into(), 1)));
        assert_eq!(regex("/fix.*test/i"), Some(("/…/".into(), 0)));
        assert_eq!(regex("/a|b/"), Some(("/…/".into(), 0)));
        // Leftmost construct wins.
        assert_eq!(regex("^a.*b$"), Some(("^".into(), 0)));
        assert_eq!(regex("ünï.*"), Some((".*".into(), 5)));
    }

    #[test]
    fn text_that_only_resembles_a_regular_expression_is_not_one() {
        for term in [
            "/usr/lib/",
            "/tmp/",
            "[WIP]",
            "src/main.rs",
            "v1.2.3",
            "...",
            "$HOME",
            "$",
            "a{b}",
            "{3}",
            "C++",
            "what?",
            "a.b",
            "end.",
            "/a.b/c",
        ] {
            assert_eq!(regex(term), None, "{term}");
        }
    }

    #[test]
    fn a_regex_term_is_refused_and_a_quoted_one_is_text() {
        let error = classify("foo|bar").expect_err("regex");
        assert_eq!(error.code, ErrorCode::RegexUnsupported);
        assert!(error.message.contains("quote the term"));
        assert_eq!(
            classify(r#""foo|bar""#),
            Ok(TextTerm {
                kind: TextKind::Phrase,
                text: "foo|bar".into()
            })
        );
    }
}
