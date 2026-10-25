// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A lexer for PostgreSQL's SQL dialect, faithful to the server's own
//! lexical rules so that the broker splits and reads a statement exactly as
//! the server will (<https://www.postgresql.org/docs/current/sql-syntax-lexical.html>,
//! and `src/backend/parser/scan.l`).
//!
//! The points where a looser lexer would disagree with the server, and so
//! let a statement hide a second one or a keyword inside what it took for a
//! comment or a string, are the ones handled carefully here:
//!
//! - block comments **nest** (`/* a /* b */ still a comment */`), and an
//!   unterminated one is an error;
//! - `--` and `/*` start a comment even in the middle of an operator
//!   (`1+--x` is `1+` and a comment);
//! - a string is `'…'` with `''` as the quote; `E'…'` also takes backslash
//!   escapes, so `E'\''` is one string. Without the `E` prefix a backslash is
//!   an ordinary character, which holds because the broker pins
//!   `standard_conforming_strings = on` upstream and refuses to let it change;
//! - `U&'…'`, `B'…'`, `X'…'` and `N'…'` are strings too;
//! - dollar quoting: `$tag$ … $tag$` with an optional tag that follows the
//!   rules of an unquoted identifier without `$`, while `$1` is a parameter;
//! - quoted identifiers `"…"` with `""` as the quote, and `U&"…"`;
//! - unquoted identifiers may contain any byte at or above `0x80`, as the
//!   server treats them as letters.
//!
//! Anything the lexer does not recognize (an unterminated string, comment
//! or quoted identifier, a stray character such as `\` or `{`) is an error,
//! and the broker refuses the statement: what it cannot read, it does not
//! forward.

/// One token. `start..end` is its byte span in the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    /// An unquoted identifier or keyword, ASCII-lowercased as the server
    /// folds it.
    Word(String),
    /// A quoted identifier, with its quotes removed and `""` unescaped.
    QuotedIdent(String),
    /// A string constant of any form, or a dollar-quoted string.
    String,
    /// A numeric constant.
    Number,
    /// A positional parameter (`$1`).
    Param,
    /// An operator (`+`, `<>`, `::` is [`Self::Punct`]).
    Operator(String),
    /// `(`, `)`, `[`, `]`, `,`, `;`, `:`, `.`, `::`.
    Punct(&'static str),
}

/// Why a text could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError(pub String);

/// The server's whitespace characters (`scan.l`: `space [ \t\n\r\f\v]`).
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b)
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_ident_continue(byte: u8) -> bool {
    is_ident_start(byte) || byte.is_ascii_digit() || byte == b'$'
}

/// The characters operators are made of (`scan.l`: `op_chars`).
fn is_op_char(byte: u8) -> bool {
    matches!(
        byte,
        b'~' | b'!'
            | b'@'
            | b'#'
            | b'^'
            | b'&'
            | b'|'
            | b'`'
            | b'?'
            | b'+'
            | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'<'
            | b'>'
            | b'='
    )
}

/// Split `sql` into tokens, comments and whitespace dropped.
///
/// # Errors
///
/// Any construct the lexer does not recognize, or one left unterminated.
pub fn lex(sql: &str) -> Result<Vec<Token>, LexError> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = bytes[i];
        if is_space(byte) {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"--") {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            i = skip_block_comment(bytes, i)?;
            continue;
        }
        let start = i;
        // Prefixed strings and identifiers: E'…', B'…', X'…', N'…', U&'…',
        // U&"…". The prefix must touch the quote.
        if let Some((kind, end)) = prefixed_literal(bytes, i)? {
            tokens.push(Token { kind, start, end });
            i = end;
            continue;
        }
        match byte {
            b'\'' => {
                let end = skip_standard_string(bytes, i + 1)?;
                tokens.push(Token {
                    kind: TokenKind::String,
                    start,
                    end,
                });
                i = end;
            }
            b'"' => {
                let (name, end) = quoted_identifier(bytes, i + 1)?;
                tokens.push(Token {
                    kind: TokenKind::QuotedIdent(name),
                    start,
                    end,
                });
                i = end;
            }
            b'$' => {
                if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    let mut end = i + 1;
                    while end < bytes.len() && bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                    if end < bytes.len() && is_ident_continue(bytes[end]) {
                        return Err(LexError("trailing junk after a parameter".into()));
                    }
                    tokens.push(Token {
                        kind: TokenKind::Param,
                        start,
                        end,
                    });
                    i = end;
                } else if let Some(end) = dollar_quoted(bytes, i)? {
                    tokens.push(Token {
                        kind: TokenKind::String,
                        start,
                        end,
                    });
                    i = end;
                } else {
                    return Err(LexError("a stray `$`".into()));
                }
            }
            b'0'..=b'9' => {
                let end = number(bytes, i)?;
                tokens.push(Token {
                    kind: TokenKind::Number,
                    start,
                    end,
                });
                i = end;
            }
            b'.' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                let end = number(bytes, i)?;
                tokens.push(Token {
                    kind: TokenKind::Number,
                    start,
                    end,
                });
                i = end;
            }
            b'(' | b')' | b'[' | b']' | b',' | b';' | b'.' => {
                let punct = match byte {
                    b'(' => "(",
                    b')' => ")",
                    b'[' => "[",
                    b']' => "]",
                    b',' => ",",
                    b';' => ";",
                    _ => ".",
                };
                tokens.push(Token {
                    kind: TokenKind::Punct(punct),
                    start,
                    end: i + 1,
                });
                i += 1;
            }
            b':' => {
                if bytes.get(i + 1) == Some(&b':') {
                    tokens.push(Token {
                        kind: TokenKind::Punct("::"),
                        start,
                        end: i + 2,
                    });
                    i += 2;
                } else if bytes.get(i + 1) == Some(&b'=') {
                    // `:=`, named-argument notation like `=>`.
                    tokens.push(Token {
                        kind: TokenKind::Operator(":=".into()),
                        start,
                        end: i + 2,
                    });
                    i += 2;
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Punct(":"),
                        start,
                        end: i + 1,
                    });
                    i += 1;
                }
            }
            _ if is_op_char(byte) => {
                let end = operator(bytes, i);
                tokens.push(Token {
                    kind: TokenKind::Operator(sql[i..end].to_string()),
                    start,
                    end,
                });
                i = end;
            }
            _ if is_ident_start(byte) => {
                let mut end = i + 1;
                while end < bytes.len() && is_ident_continue(bytes[end]) {
                    end += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::Word(sql[i..end].to_ascii_lowercase()),
                    start,
                    end,
                });
                i = end;
            }
            _ => {
                return Err(LexError(format!(
                    "unexpected character {:?}",
                    char::from(byte)
                )));
            }
        }
    }
    Ok(tokens)
}

/// Skip a (nested) block comment starting at `i` (`/*`); the index after it.
fn skip_block_comment(bytes: &[u8], mut i: usize) -> Result<usize, LexError> {
    let mut depth = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if bytes[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Ok(i);
            }
        } else {
            i += 1;
        }
    }
    Err(LexError("an unterminated block comment".into()))
}

/// The end of a standard string whose body starts at `i` (after `'`).
fn skip_standard_string(bytes: &[u8], mut i: usize) -> Result<usize, LexError> {
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            return Ok(i + 1);
        }
        i += 1;
    }
    Err(LexError("an unterminated string".into()))
}

/// The end of an escape string whose body starts at `i` (after `E'`):
/// backslash escapes the next byte, `''` is a quote.
fn skip_escape_string(bytes: &[u8], mut i: usize) -> Result<usize, LexError> {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'\'' if bytes.get(i + 1) == Some(&b'\'') => i += 2,
            b'\'' => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err(LexError("an unterminated escape string".into()))
}

/// A quoted identifier whose body starts at `i` (after `"`).
fn quoted_identifier(bytes: &[u8], mut i: usize) -> Result<(String, usize), LexError> {
    let mut name = Vec::new();
    while i < bytes.len() {
        if bytes[i] == b'"' {
            if bytes.get(i + 1) == Some(&b'"') {
                name.push(b'"');
                i += 2;
                continue;
            }
            if name.is_empty() {
                return Err(LexError("a zero-length quoted identifier".into()));
            }
            let name = String::from_utf8(name)
                .map_err(|_| LexError("a quoted identifier is not UTF-8".into()))?;
            return Ok((name, i + 1));
        }
        name.push(bytes[i]);
        i += 1;
    }
    Err(LexError("an unterminated quoted identifier".into()))
}

/// `E'`, `B'`, `X'`, `N'`, `U&'` and `U&"` literals starting at `i`.
fn prefixed_literal(bytes: &[u8], i: usize) -> Result<Option<(TokenKind, usize)>, LexError> {
    let lower = |offset: usize| bytes.get(i + offset).map(u8::to_ascii_lowercase);
    match (lower(0), lower(1), lower(2)) {
        (Some(b'e'), Some(b'\''), _) => {
            Ok(Some((TokenKind::String, skip_escape_string(bytes, i + 2)?)))
        }
        (Some(b'b' | b'x' | b'n'), Some(b'\''), _) => Ok(Some((
            TokenKind::String,
            skip_standard_string(bytes, i + 2)?,
        ))),
        (Some(b'u'), Some(b'&'), Some(b'\'')) => Ok(Some((
            TokenKind::String,
            skip_standard_string(bytes, i + 3)?,
        ))),
        (Some(b'u'), Some(b'&'), Some(b'"')) => {
            let (name, end) = quoted_identifier(bytes, i + 3)?;
            Ok(Some((TokenKind::QuotedIdent(name), end)))
        }
        _ => Ok(None),
    }
}

/// A dollar-quoted string starting at `i` (`$`): `Ok(None)` when `$` does
/// not start one.
fn dollar_quoted(bytes: &[u8], i: usize) -> Result<Option<usize>, LexError> {
    // The opening delimiter: `$`, an optional tag (identifier rules, no `$`,
    // not starting with a digit), `$`.
    let mut j = i + 1;
    if j < bytes.len() && is_ident_start(bytes[j]) {
        j += 1;
        while j < bytes.len() && (is_ident_start(bytes[j]) || bytes[j].is_ascii_digit()) {
            j += 1;
        }
    }
    if bytes.get(j) != Some(&b'$') {
        return Ok(None);
    }
    let delimiter = &bytes[i..=j];
    let body = j + 1;
    let mut k = body;
    while k + delimiter.len() <= bytes.len() {
        if &bytes[k..k + delimiter.len()] == delimiter {
            return Ok(Some(k + delimiter.len()));
        }
        k += 1;
    }
    Err(LexError("an unterminated dollar-quoted string".into()))
}

/// The end of a numeric constant starting at `i`: decimal digits with an
/// optional fraction and exponent, or a `0x`, `0o` or `0b` integer, each with
/// `_` separators. A numeric constant immediately followed by an identifier
/// character is an error, as in PostgreSQL 15 and later ("trailing junk"):
/// older servers would split `1into` into `1` and `into`, so accepting it
/// would let a keyword hide inside what the broker took for a number.
fn number(bytes: &[u8], start: usize) -> Result<usize, LexError> {
    let digits = |mut i: usize, ok: fn(u8) -> bool| {
        while i < bytes.len() && (ok(bytes[i]) || bytes[i] == b'_') {
            i += 1;
        }
        i
    };
    let mut i = start;
    let radix = (bytes.get(i) == Some(&b'0'))
        .then(|| bytes.get(i + 1).map(u8::to_ascii_lowercase))
        .flatten();
    match radix {
        Some(b'x') => i = digits(i + 2, |b| b.is_ascii_hexdigit()),
        Some(b'o') => i = digits(i + 2, |b| (b'0'..=b'7').contains(&b)),
        Some(b'b') => i = digits(i + 2, |b| b == b'0' || b == b'1'),
        _ => {
            i = digits(i, |b| b.is_ascii_digit());
            if bytes.get(i) == Some(&b'.') && bytes.get(i + 1) != Some(&b'.') {
                i = digits(i + 1, |b| b.is_ascii_digit());
            }
            if matches!(bytes.get(i), Some(b'e' | b'E')) {
                let mut j = i + 1;
                if matches!(bytes.get(j), Some(b'+' | b'-')) {
                    j += 1;
                }
                if bytes.get(j).is_some_and(u8::is_ascii_digit) {
                    i = digits(j, |b| b.is_ascii_digit());
                }
            }
        }
    }
    if i < bytes.len() && is_ident_continue(bytes[i]) {
        return Err(LexError("trailing junk after a numeric constant".into()));
    }
    Ok(i)
}

/// The end of an operator starting at `i`. As in the server, an operator
/// never contains `--` or `/*` (they start a comment), and a multi-character
/// operator ending in `+` or `-` keeps that sign only if it also contains
/// one of `~ ! @ # % ^ & | \` ?`.
fn operator(bytes: &[u8], i: usize) -> usize {
    let mut end = i;
    while end < bytes.len() && is_op_char(bytes[end]) {
        if bytes[end..].starts_with(b"--") || bytes[end..].starts_with(b"/*") {
            break;
        }
        end += 1;
    }
    if end == i {
        // `--` or `/*` at `i` is handled by the caller; never reached.
        return i + 1;
    }
    let text = &bytes[i..end];
    if text.len() > 1 && matches!(text.last(), Some(b'+' | b'-')) {
        let special = text.iter().any(|b| {
            matches!(
                b,
                b'~' | b'!' | b'@' | b'#' | b'%' | b'^' | b'&' | b'|' | b'`' | b'?'
            )
        });
        if !special {
            let mut trimmed = end;
            while trimmed > i + 1 && matches!(bytes[trimmed - 1], b'+' | b'-') {
                trimmed -= 1;
            }
            return trimmed;
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(sql: &str) -> Vec<String> {
        lex(sql)
            .unwrap()
            .into_iter()
            .filter_map(|token| match token.kind {
                TokenKind::Word(word) => Some(word),
                _ => None,
            })
            .collect()
    }

    fn semicolons(sql: &str) -> usize {
        lex(sql).unwrap().iter().filter(|t| t.kind == TokenKind::Punct(";")).count()
    }

    #[test]
    fn nested_comments_hide_nothing_and_unterminated_ones_fail() {
        assert_eq!(
            words("SELECT 1 /* a /* b */ DELETE */ FROM t"),
            ["select", "from", "t"]
        );
        assert!(lex("SELECT 1 /* a /* b */ DELETE FROM t").is_err());
        assert_eq!(words("SELECT 1 -- ; DROP TABLE t\n, 2"), ["select"]);
        assert_eq!(semicolons("SELECT 1 -- ; DROP TABLE t"), 0);
    }

    #[test]
    fn strings_of_every_form_are_opaque() {
        assert_eq!(semicolons("SELECT 'a;b'"), 0);
        assert_eq!(semicolons("SELECT 'it''s; fine'"), 0);
        assert_eq!(semicolons(r"SELECT E'\'; DELETE FROM t; --'"), 0);
        assert_eq!(
            semicolons(r"SELECT 'a\'; DELETE FROM t"),
            1,
            "no E: the backslash is literal"
        );
        assert_eq!(semicolons("SELECT $$;DELETE$$, $x$ $$ ; $x$"), 0);
        assert_eq!(semicolons("SELECT U&'d\\0061t;a', B'01', X'1F', N'x;'"), 0);
        assert!(lex("SELECT 'open").is_err());
        assert!(lex("SELECT $tag$ open").is_err());
        assert!(lex(r"SELECT E'\'").is_err());
    }

    #[test]
    fn identifiers_parameters_and_operators() {
        let tokens = lex(r#"SELECT "Delete""x", $1, a.b::int FROM t WHERE c<>-1"#).unwrap();
        assert!(tokens.contains(&Token {
            kind: TokenKind::QuotedIdent("Delete\"x".into()),
            start: 7,
            end: 18
        }));
        assert!(tokens.iter().any(|t| t.kind == TokenKind::Param));
        assert!(tokens.iter().any(|t| t.kind == TokenKind::Punct("::")));
        assert!(tokens.iter().any(|t| t.kind == TokenKind::Operator("<>".into())));
        // `--` inside an operator starts a comment.
        assert_eq!(words("SELECT 1 +-- DELETE\n 2"), ["select"]);
        assert!(lex("SELECT \\x").is_err());
        assert!(lex("SELECT {1}").is_err());
        assert!(lex(r#"SELECT """#).is_err(), "zero-length identifier");
        // High-bit bytes are identifier characters.
        assert_eq!(
            words("SELECT naïve FROM t"),
            ["select", "naïve", "from", "t"]
        );
    }
}
