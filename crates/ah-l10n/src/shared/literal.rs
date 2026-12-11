// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The grammar of a source-text literal and its Fluent encoding.
//!
//! A literal (`t!("{$user} replied")`) is plain text with two kinds of
//! placeable: `{$name}`, a placeholder bound by a named argument, and
//! `{"…"}`, a Fluent string literal used to write a brace (`{"{"}`). Any other
//! `{` or `}` is an error, so what a translator sees is exactly what the
//! source shows (specs/Localization.md § Message API).
//!
//! [`encode_pattern`] turns a literal into a Fluent pattern that renders back
//! to the same text: Fluent trims leading and trailing blanks, drops blank
//! lines at the edges and treats `[`, `*` and `.` at a line start as syntax, so
//! those characters are written as string-literal placeables.
//!
//! Compiled into `ah-l10n` and `ah-l10n-macros` through `#[path]`.

/// One piece of a literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Text shown as written.
    Text(String),
    /// A `{$name}` placeholder.
    Var(String),
    /// A `{"…"}` string literal; the field is the decoded text.
    Str(String),
}

/// Whether `name` is a placeholder name: an ASCII letter, then ASCII letters,
/// digits and `_`. That is both a Fluent identifier and a Rust identifier, so
/// an unbound placeholder can capture a local of the same name.
pub fn is_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Splits a literal into pieces, or explains the first syntax error.
pub fn scan(text: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        match c {
            '{' => {
                if !plain.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut plain)));
                }
                let (piece, after) = scan_placeable(rest)?;
                pieces.push(piece);
                rest = after;
            }
            '}' => {
                return Err("a lone `}` in the text; write it as {\"}\"}".to_string());
            }
            _ => {
                plain.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    if !plain.is_empty() {
        pieces.push(Piece::Text(plain));
    }
    Ok(pieces)
}

fn scan_placeable(input: &str) -> Result<(Piece, &str), String> {
    let body = &input[1..];
    if let Some(after_dollar) = body.strip_prefix('$') {
        let end = after_dollar
            .find('}')
            .ok_or_else(|| "an unclosed `{$` placeholder".to_string())?;
        let name = &after_dollar[..end];
        if !is_var_name(name) {
            return Err(format!(
                "`{{${name}}}` is not a placeholder: a name is an ASCII letter, then letters, digits and `_`"
            ));
        }
        return Ok((Piece::Var(name.to_string()), &after_dollar[end + 1..]));
    }
    if let Some(after_quote) = body.strip_prefix('"') {
        let mut decoded = String::new();
        let mut chars = after_quote.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    let after = &after_quote[i + 1..];
                    let after = after.strip_prefix('}').ok_or_else(|| {
                        "a string literal placeable must end with `\"}`".to_string()
                    })?;
                    return Ok((Piece::Str(decoded), after));
                }
                '\\' => match chars.next() {
                    Some((_, '"')) => decoded.push('"'),
                    Some((_, '\\')) => decoded.push('\\'),
                    Some((j, 'u')) => {
                        let hex = after_quote.get(j + 1..j + 5).ok_or("a short \\u escape")?;
                        let ch = u32::from_str_radix(hex, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or_else(|| format!("an invalid escape \\u{hex}"))?;
                        decoded.push(ch);
                        for _ in 0..4 {
                            chars.next();
                        }
                    }
                    _ => return Err("an unknown escape in a string literal placeable".to_string()),
                },
                '\n' | '\r' => {
                    return Err("a line break inside a string literal placeable".to_string());
                }
                _ => decoded.push(c),
            }
        }
        return Err("an unclosed string literal placeable".to_string());
    }
    Err("a `{` that starts neither `{$name}` nor `{\"…\"}`; write a brace as {\"{\"}".to_string())
}

/// The placeholder names of a literal, in first-use order, without repeats.
pub fn placeholders(pieces: &[Piece]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for piece in pieces {
        if let Piece::Var(name) = piece {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    names
}

/// Text a [`Piece::Str`] or escaped run is written as: a Fluent string literal.
fn quoted(text: &str) -> String {
    let mut out = String::from("{\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\r' | '\n' => out.push_str(&format!("\\u{:04X}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push_str("\"}");
    out
}

/// One output line: already-encoded fragments plus whether each is raw text.
struct Line {
    fragments: Vec<(String, bool)>,
}

/// Encodes pieces as a Fluent pattern. Continuation lines are prefixed with
/// `indent` (at least one space). The result renders back to the literal.
pub fn encode_pattern(pieces: &[Piece], indent: &str) -> String {
    debug_assert!(!indent.is_empty() && indent.chars().all(|c| c == ' '));
    let mut lines = vec![Line {
        fragments: Vec::new(),
    }];
    for piece in pieces {
        match piece {
            Piece::Text(text) => {
                let text = text.replace("\r\n", "\n");
                let mut first = true;
                for segment in text.split('\n') {
                    if !first {
                        lines.push(Line {
                            fragments: Vec::new(),
                        });
                    }
                    first = false;
                    if !segment.is_empty() {
                        lines
                            .last_mut()
                            .expect("one line")
                            .fragments
                            .push((segment.to_string(), true));
                    }
                }
            }
            Piece::Var(name) => {
                lines
                    .last_mut()
                    .expect("one line")
                    .fragments
                    .push((format!("{{${name}}}"), false));
            }
            Piece::Str(text) => {
                lines.last_mut().expect("one line").fragments.push((quoted(text), false));
            }
        }
    }
    let encoded: Vec<String> = lines.into_iter().map(encode_line).collect();
    encoded.join(&format!("\n{indent}"))
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn encode_line(line: Line) -> String {
    if line.fragments.is_empty() {
        // An empty line would be dropped at the pattern's edges; keep it.
        return "{\"\"}".to_string();
    }
    let count = line.fragments.len();
    let mut out = String::new();
    for (index, (fragment, raw)) in line.fragments.into_iter().enumerate() {
        if !raw {
            out.push_str(&fragment);
            continue;
        }
        let mut text: &str = &fragment;
        let mut head = String::new();
        let mut tail = String::new();
        if index == 0 {
            let trimmed = text.trim_start_matches(is_blank);
            let blanks = &text[..text.len() - trimmed.len()];
            if !blanks.is_empty() {
                head.push_str(&quoted(blanks));
            }
            text = trimmed;
            if let Some(c) = text.chars().next() {
                if head.is_empty() && matches!(c, '[' | '*' | '.') {
                    head.push_str(&quoted(&c.to_string()));
                    text = &text[1..];
                }
            }
        }
        if index + 1 == count {
            let trimmed = text.trim_end_matches(is_blank);
            let blanks = &text[trimmed.len()..];
            if !blanks.is_empty() {
                tail = quoted(blanks);
            }
            text = trimmed;
        }
        out.push_str(&head);
        // A lone CR inside a line is not Fluent text; write it escaped.
        for (i, part) in text.split('\r').enumerate() {
            if i > 0 {
                out.push_str(&quoted("\r"));
            }
            out.push_str(part);
        }
        out.push_str(&tail);
    }
    out
}

/// A whole Fluent entry `id = pattern` for a `t!` literal.
pub fn literal_entry(id: &str, pieces: &[Piece]) -> String {
    format!("{id} = {}\n", encode_pattern(pieces, "    "))
}

/// A whole Fluent entry for a `tn!` plural helper: a select on `count` over
/// the CLDR categories `one` and `other`.
pub fn plural_entry(id: &str, count: &str, singular: &[Piece], plural: &[Piece]) -> String {
    let indent = "            ";
    format!(
        "{id} =\n    {{ ${count} ->\n        [one] {}\n       *[other] {}\n    }}\n",
        encode_pattern(singular, indent),
        encode_pattern(plural, indent)
    )
}
