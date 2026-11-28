// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The completion token under the cursor, by the rules of `ah autocomplete`
//! and the TUI dashboard: a trigger counts only at a token start (the row's
//! start, or after whitespace, `"` or `'`); an odd number of backticks before
//! the cursor on its row is a command (`` ` ``) token; `//` is no token; any
//! other word is a term token.

/// What a token completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ComposerTrigger {
    /// `@`: files.
    At,
    /// `/`: workflows and the agent's commands.
    Slash,
    /// `` ` ``: shell commands.
    Backtick,
    /// A plain word: workspace terms.
    Term,
}

impl ComposerTrigger {
    /// The character the replacement starts with; none for a term.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::At => "@",
            Self::Slash => "/",
            Self::Backtick => "`",
            Self::Term => "",
        }
    }
}

/// The token under the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerToken {
    pub trigger: ComposerTrigger,
    /// The text after the trigger up to the cursor (the whole word for a term).
    pub needle: String,
    /// Byte offset where the replacement starts (the trigger's position).
    pub start: usize,
    /// Byte offset where it ends (the cursor).
    pub end: usize,
}

fn is_token_boundary(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'')
}

/// The token of `line` that ends at byte offset `cursor`; `None` when the
/// cursor is on no token (after a boundary, inside a word with a trigger
/// in its middle, on `//`).
pub fn token_at(line: &str, cursor: usize) -> Option<ComposerToken> {
    let cursor = cursor.min(line.len());
    if !line.is_char_boundary(cursor) {
        return None;
    }
    let row_start = line[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let row = &line[row_start..cursor];

    // Inside an open backtick span: a command token from after the backtick.
    if row.matches('`').count() % 2 == 1 {
        let tick = row.rfind('`')?;
        return Some(ComposerToken {
            trigger: ComposerTrigger::Backtick,
            needle: row[tick + 1..].to_string(),
            start: row_start + tick,
            end: cursor,
        });
    }

    let mut token_start = row.len();
    for (idx, ch) in row.char_indices().rev() {
        if is_token_boundary(ch) {
            break;
        }
        token_start = idx;
    }
    let token = &row[token_start..];
    if token.is_empty() {
        return None;
    }
    let mut chars = token.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    let trigger = match first {
        '@' => ComposerTrigger::At,
        '/' if rest.starts_with('/') => return None,
        '/' => ComposerTrigger::Slash,
        '`' => return None,
        _ => {
            // A term is a word: no trigger inside it, no path or address.
            if token.contains(['@', '/', '`']) {
                return None;
            }
            return Some(ComposerToken {
                trigger: ComposerTrigger::Term,
                needle: token.to_string(),
                start: row_start + token_start,
                end: cursor,
            });
        }
    };
    Some(ComposerToken {
        trigger,
        needle: rest.to_string(),
        start: row_start + token_start,
        end: cursor,
    })
}

/// A UTF-16 code-unit offset into `line` as a byte offset (what a browser's
/// `selectionStart` is); past the end is the end.
pub fn utf16_to_byte_offset(line: &str, utf16: usize) -> usize {
    let mut units = 0usize;
    for (idx, ch) in line.char_indices() {
        if units >= utf16 {
            return idx;
        }
        units += ch.len_utf16();
    }
    line.len()
}

/// A byte offset into `line` as UTF-16 code units.
pub fn byte_to_utf16_offset(line: &str, byte: usize) -> usize {
    line[..byte.min(line.len())].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: &str) -> Option<ComposerToken> {
        token_at(line, line.len())
    }

    #[test]
    fn triggers_count_only_at_a_token_start() {
        let t = at("look at @src/ma").unwrap();
        assert_eq!(
            (t.trigger, t.needle.as_str(), t.start),
            (ComposerTrigger::At, "src/ma", 8)
        );
        assert_eq!(at("run /deploy").unwrap().trigger, ComposerTrigger::Slash);
        assert_eq!(at("'@x").unwrap().trigger, ComposerTrigger::At);
        assert_eq!(at("mail user@example.com"), None);
        assert_eq!(at("see src/lib.rs"), None);
        assert_eq!(at("a //comment"), None);
        assert_eq!(at("trailing space "), None);
    }

    #[test]
    fn an_open_backtick_is_a_command_token() {
        let t = at("run `git ch").unwrap();
        assert_eq!(
            (t.trigger, t.needle.as_str(), t.start),
            (ComposerTrigger::Backtick, "git ch", 4)
        );
        assert_eq!(
            at("ran `ls` then auth").unwrap().trigger,
            ComposerTrigger::Term
        );
    }

    #[test]
    fn a_plain_word_is_a_term_and_only_the_cursor_row_counts() {
        let t = at("first @x\nsecond authen").unwrap();
        assert_eq!(
            (t.trigger, t.needle.as_str(), t.start),
            (ComposerTrigger::Term, "authen", 16)
        );
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        let line = "é😀@x";
        assert_eq!(utf16_to_byte_offset(line, 3), "é😀".len());
        assert_eq!(byte_to_utf16_offset(line, "é😀".len()), 3);
        assert_eq!(utf16_to_byte_offset(line, 99), line.len());
    }
}
