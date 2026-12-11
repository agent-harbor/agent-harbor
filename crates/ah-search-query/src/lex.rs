// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared filter language's tokenizer and shortcuts, as
//! `webui/shared/src/lib/filter-language.ts` reads them (`splitTerms`,
//! `desugarFilterTerm`, `FILTER_TERM`). Each function mirrors its
//! TypeScript counterpart; the conformance fixtures check that they agree.

use crate::Span;

/// Whether `c` is whitespace as JavaScript's `\s` defines it
/// (<https://tc39.es/ecma262/#sec-white-space> and line terminators), so a
/// query splits into the same terms here and in the WebUI. It differs from
/// [`char::is_whitespace`]: it includes U+FEFF and excludes U+0085.
pub(crate) fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// One whitespace-separated term of the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawTerm<'a> {
    pub span: Span,
    pub text: &'a str,
}

/// Splits the input into terms at whitespace outside double quotes. Inside
/// quotes a backslash escapes the next character. A quote left open extends
/// its term to the last non-whitespace character of the input.
pub(crate) fn split_terms(input: &str) -> Vec<RawTerm<'_>> {
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let byte_at = |index: usize| chars.get(index).map_or(input.len(), |&(byte, _)| byte);
    let length = chars.len();
    let mut terms = Vec::new();
    let mut i = 0;
    while i < length {
        while i < length && is_js_whitespace(chars[i].1) {
            i += 1;
        }
        if i >= length {
            break;
        }
        let start = i;
        let mut in_quote = false;
        while i < length {
            let ch = chars[i].1;
            if in_quote {
                if ch == '\\' && i + 1 < length {
                    i += 2;
                    continue;
                }
                if ch == '"' {
                    in_quote = false;
                }
            } else {
                if is_js_whitespace(ch) {
                    break;
                }
                if ch == '"' {
                    in_quote = true;
                }
            }
            i += 1;
        }
        let mut end = i;
        while in_quote && end > start && is_js_whitespace(chars[end - 1].1) {
            end -= 1;
        }
        let span = Span {
            start: byte_at(start),
            end: byte_at(end),
        };
        terms.push(RawTerm {
            span,
            text: &input[span.start..span.end],
        });
    }
    terms
}

/// Whether `text` is a key name: an ASCII letter, then ASCII letters,
/// digits or `_`.
pub(crate) fn is_key_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The length in bytes of a leading `-?key:` of `text` (`FILTER_TERM`), with
/// whether it is negated and the key as typed.
pub(crate) fn filter_prefix(text: &str) -> Option<(usize, bool, &str)> {
    let negated = text.starts_with('-');
    let body = if negated { &text[1..] } else { text };
    let colon = body.find(':')?;
    let key = &body[..colon];
    is_key_name(key).then_some((usize::from(negated) + colon + 1, negated, key))
}

/// A term as the parser reads it, after the shortcuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Desugared {
    /// A lone `?`, or `?` and the start of a key: no search term.
    Pending,
    /// Anything else.
    Term {
        /// The term as `key:value`, or the term itself when it is no shortcut.
        text: String,
        /// Bytes of the typed term that stand for `prefix` (`-#`, `?key:`).
        typed_prefix_len: usize,
        /// The canonical key part (`-branch:`); empty for no shortcut.
        prefix: String,
    },
}

/// Reads the shortcuts of one typed term: `?`, `?key:`, a sigil `sigil_key`
/// maps to a key, and the `-` before any of them.
pub(crate) fn desugar(text: &str, sigil_key: impl Fn(char) -> Option<String>) -> Desugared {
    let negated = text.starts_with('-');
    let body = if negated { &text[1..] } else { text };
    let as_is = || Desugared::Term {
        text: text.to_string(),
        typed_prefix_len: 0,
        prefix: String::new(),
    };
    if let Some(after_question) = body.strip_prefix('?') {
        if !after_question.starts_with('-') {
            if let Some((key_len, _, key)) = filter_prefix(after_question) {
                let prefix = format!("{}{key}:", if negated { "-" } else { "" });
                let typed_prefix_len = usize::from(negated) + 1 + key_len;
                return Desugared::Term {
                    text: format!("{prefix}{}", &text[typed_prefix_len..]),
                    typed_prefix_len,
                    prefix,
                };
            }
        }
        if after_question.is_empty() || is_key_name(after_question) {
            return Desugared::Pending;
        }
        return as_is();
    }
    let sigil = body.chars().next().filter(|c| matches!(c, '#' | '@' | '!'));
    if let Some((sigil, key)) = sigil.and_then(|sigil| sigil_key(sigil).map(|key| (sigil, key))) {
        let prefix = format!("{}{key}:", if negated { "-" } else { "" });
        let typed_prefix_len = usize::from(negated) + sigil.len_utf8();
        return Desugared::Term {
            text: format!("{prefix}{}", &text[typed_prefix_len..]),
            typed_prefix_len,
            prefix,
        };
    }
    as_is()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(input: &str) -> Vec<&str> {
        split_terms(input).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn splits_at_whitespace_outside_quotes() {
        assert_eq!(texts("  a  b\tc\n"), ["a", "b", "c"]);
        assert_eq!(
            texts(r#"title:"flaky test" x"#),
            [r#"title:"flaky test""#, "x"]
        );
        assert_eq!(texts(r#""a \" b" c"#), [r#""a \" b""#, "c"]);
        assert!(texts("   ").is_empty());
    }

    #[test]
    fn an_open_quote_runs_to_the_end_without_trailing_whitespace() {
        let terms = split_terms(r#"x "open phrase   "#);
        assert_eq!(terms[1].text, r#""open phrase"#);
        assert_eq!(terms[1].span, Span { start: 2, end: 14 });
    }

    #[test]
    fn javascript_whitespace_is_the_separator() {
        assert_eq!(texts("a\u{FEFF}b"), ["a", "b"]);
        assert_eq!(texts("a\u{3000}b"), ["a", "b"]);
        assert_eq!(texts("a\u{85}b"), ["a\u{85}b"]);
    }

    #[test]
    fn spans_are_bytes_of_unicode_input() {
        let terms = split_terms("ünï cödé");
        assert_eq!(terms[1].span, Span { start: 6, end: 12 });
        assert_eq!(&"ünï cödé"[terms[1].span.start..terms[1].span.end], "cödé");
    }

    #[test]
    fn filter_prefix_reads_key_and_negation() {
        assert_eq!(filter_prefix("agent:x"), Some((6, false, "agent")));
        assert_eq!(filter_prefix("-Agent:x"), Some((7, true, "Agent")));
        assert_eq!(filter_prefix("12:30"), None);
        assert_eq!(filter_prefix("café:x"), None);
        assert_eq!(filter_prefix("--a:x"), None);
    }

    fn sigils(c: char) -> Option<String> {
        match c {
            '@' => Some("agent".into()),
            '#' => Some("branch".into()),
            _ => None,
        }
    }

    #[test]
    fn desugars_the_shortcuts() {
        assert_eq!(desugar("?", sigils), Desugared::Pending);
        assert_eq!(desugar("-?ti", sigils), Desugared::Pending);
        assert_eq!(
            desugar("?title:x", sigils),
            Desugared::Term {
                text: "title:x".into(),
                typed_prefix_len: 7,
                prefix: "title:".into()
            }
        );
        assert_eq!(
            desugar("-?host:a", sigils),
            Desugared::Term {
                text: "-host:a".into(),
                typed_prefix_len: 7,
                prefix: "-host:".into()
            }
        );
        assert_eq!(
            desugar("-@codex", sigils),
            Desugared::Term {
                text: "-agent:codex".into(),
                typed_prefix_len: 2,
                prefix: "-agent:".into()
            }
        );
        assert_eq!(
            desugar("!urgent", sigils),
            Desugared::Term {
                text: "!urgent".into(),
                typed_prefix_len: 0,
                prefix: String::new()
            }
        );
        assert_eq!(
            desugar("?1x", sigils),
            Desugared::Term {
                text: "?1x".into(),
                typed_prefix_len: 0,
                prefix: String::new()
            }
        );
    }
}
