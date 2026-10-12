// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sigil tokens typed into the launcher prompt.
//!
//! The launcher keeps the prompt as plain text, matching the TUI and WebUI
//! task-entry surfaces. `@name` and `/name` tokens are found here; the view
//! model resolves them against the active mode's catalog (agents, repositories
//! and files in task mode; services and capabilities in chat mode).

/// One `@` or `/` token found in the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigilToken {
    /// Byte offset of the sigil.
    pub start: usize,
    /// Byte offset one past the token, excluding trailing punctuation.
    pub end: usize,
    pub sigil: char,
    /// Text after the sigil, without the `*N` count suffix.
    pub name: String,
    /// Repeat count from a `*N` suffix; 1 when absent.
    pub count: u32,
}

const TRAILING_PUNCTUATION: &[char] = &[',', '.', ';', ':', '!', '?', ')', ']', '"', '\''];
const MAX_MENTION_COUNT: u32 = 9;

/// Find every whitespace-delimited token that starts with `@` or `/`.
///
/// A token must start the prompt or follow whitespace or an opening bracket, so
/// e-mail addresses and paths such as `src/lib.rs` are not tokens.
pub fn scan_sigil_tokens(prompt: &str) -> Vec<SigilToken> {
    let mut tokens = Vec::new();
    let mut word_start = None;
    for (index, ch) in prompt.char_indices().chain(std::iter::once((prompt.len(), ' '))) {
        if ch.is_whitespace() {
            if let Some(start) = word_start.take() {
                if let Some(token) = parse_word(prompt, start, index) {
                    tokens.push(token);
                }
            }
        } else if word_start.is_none() {
            word_start = Some(index);
        }
    }
    tokens
}

fn parse_word(prompt: &str, start: usize, end: usize) -> Option<SigilToken> {
    let word = &prompt[start..end];
    let offset = word.find(|ch| !matches!(ch, '(' | '[' | '"' | '\'')).unwrap_or(word.len());
    let start = start + offset;
    let word = &word[offset..];
    let sigil = word.chars().next()?;
    if !matches!(sigil, '@' | '/') {
        return None;
    }

    let mut body = word[sigil.len_utf8()..].trim_end_matches(TRAILING_PUNCTUATION);
    if body.is_empty() {
        return None;
    }
    let token_end = start + sigil.len_utf8() + body.len();

    let mut count = 1;
    if let Some((name, suffix)) = body.rsplit_once('*') {
        if let Ok(parsed) = suffix.parse::<u32>() {
            count = parsed.clamp(1, MAX_MENTION_COUNT);
            body = name;
        }
    }
    if body.is_empty() {
        return None;
    }

    Some(SigilToken {
        start,
        end: token_end,
        sigil,
        name: body.to_owned(),
        count,
    })
}

/// Remove the given byte ranges from the prompt and tidy the whitespace they
/// leave behind.
pub fn remove_ranges(prompt: &str, ranges: &[(usize, usize)]) -> String {
    let mut ranges = ranges.to_vec();
    ranges.sort_unstable();
    let mut out = String::with_capacity(prompt.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        if start < cursor {
            continue;
        }
        out.push_str(&prompt[cursor..start]);
        cursor = end;
    }
    out.push_str(&prompt[cursor..]);
    collapse_spaces(&out)
}

fn collapse_spaces(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let mut collapsed = String::with_capacity(line.len());
        let mut previous_space = false;
        for ch in line.chars() {
            let is_space = ch == ' ' || ch == '\t';
            if is_space && previous_space {
                continue;
            }
            previous_space = is_space;
            collapsed.push(ch);
        }
        let collapsed = collapsed
            .trim()
            .replace(" ,", ",")
            .replace(" .", ".")
            .trim_start_matches([',', ':', ';'])
            .trim_start()
            .to_owned();
        lines.push(collapsed);
    }
    lines.join("\n").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(prompt: &str) -> Vec<(char, String, u32)> {
        scan_sigil_tokens(prompt)
            .into_iter()
            .map(|token| (token.sigil, token.name, token.count))
            .collect()
    }

    #[test]
    fn scans_mentions_with_counts_and_trailing_punctuation() {
        assert_eq!(
            names("@codex*3, refactor (@crates/ah-background/src/lib.rs) then /test-rust."),
            vec![
                ('@', "codex".to_owned(), 3),
                ('@', "crates/ah-background/src/lib.rs".to_owned(), 1),
                ('/', "test-rust".to_owned(), 1),
            ]
        );
    }

    #[test]
    fn ignores_embedded_sigils_and_bare_sigils() {
        assert!(names("mail me@example.com about src/lib.rs @ / now").is_empty());
    }

    #[test]
    fn token_ranges_cover_the_sigil_and_name() {
        let prompt = "ask @claude, please";
        let token = &scan_sigil_tokens(prompt)[0];
        assert_eq!(&prompt[token.start..token.end], "@claude");
    }

    #[test]
    fn count_suffix_is_clamped_and_non_numeric_suffix_is_kept() {
        assert_eq!(names("@codex*40"), vec![('@', "codex".to_owned(), 9)]);
        assert_eq!(
            names("@notes*draft"),
            vec![('@', "notes*draft".to_owned(), 1)]
        );
    }

    #[test]
    fn removing_ranges_tidies_spaces_and_leading_commas() {
        let prompt = "@claude, compare @chatgpt and the docs";
        let tokens = scan_sigil_tokens(prompt);
        let ranges = tokens.iter().map(|token| (token.start, token.end)).collect::<Vec<_>>();
        assert_eq!(remove_ranges(prompt, &ranges), "compare and the docs");
    }
}
