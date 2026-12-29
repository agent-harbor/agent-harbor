// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Candidate tokens: where an identifier can start and end in a line of text,
//! and how a token is cleaned before it is looked up.
//!
//! `specs/Clickable-Identifiers.md` § "The annotation stage": surrounding
//! punctuation and quotes are stripped, a trailing location suffix is split
//! off, and a token is bounded (the characters around it cannot continue it,
//! so a token is never carved out of a longer word). Recognition proper is the
//! registry lookup; the shape checks here only avoid probing an index with a
//! token that cannot be one of its keys.
//!
//! Offsets are counted in Unicode scalar values (Rust `char`s) of the scanned
//! text, which is how span offsets travel (§ "Source-map format").

/// One candidate token in a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    /// The token as cited, including any location suffix.
    pub text: &'a str,
    /// First char of the token.
    pub char_start: usize,
    /// One past the last char of the token.
    pub char_end: usize,
    /// The token is an `http`/`https` URL (recognized by shape; a URL is never
    /// split into smaller candidates).
    pub url: bool,
}

/// Characters that end a word: whitespace, box-drawing and block elements
/// (TUI frames) and the glyphs agents prefix lines with (TLINK-AREQ1 lists
/// `⏺`, `●`, `⎿`, `└`, `•`, `│`).
fn is_boundary(c: char) -> bool {
    c.is_whitespace()
        || ('\u{2500}'..='\u{259F}').contains(&c)
        || matches!(
            c,
            '⏺' | '●' | '⎿' | '•' | '✻' | '✶' | '✳' | '✢' | '·' | '›' | '❯' | '▶' | '▸'
        )
}

/// Characters that separate tokens inside a word: brackets, quotes and the
/// punctuation that joins code tokens (`Read(path)`, `--file=path`,
/// `a.rs,b.rs`).
fn is_split(c: char) -> bool {
    matches!(
        c,
        '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`' | ',' | ';' | '=' | '|'
    )
}

/// Trailing characters that are sentence punctuation, never part of a token.
fn is_trailing_punct(c: char) -> bool {
    matches!(c, '.' | ':' | '!' | '?' | '*')
}

/// Leading characters that are markup around a token (`**bold**`).
fn is_leading_punct(c: char) -> bool {
    matches!(c, '*' | '_')
}

/// Append the candidate tokens of `line` to `out`, left to right.
pub fn candidates<'a>(line: &'a str, out: &mut Vec<Candidate<'a>>) {
    for_each_candidate(line, |candidate| out.push(candidate));
}

/// Call `found` with each candidate token of `line`, left to right (the
/// allocation-free form of [`candidates`]).
pub fn for_each_candidate<'a>(line: &'a str, mut found: impl FnMut(Candidate<'a>)) {
    let out = &mut found;
    // Track the (byte, char) start of the current word, so word and sub-token
    // boundaries convert between byte and char offsets without rescanning.
    let mut word_start: Option<(usize, usize)> = None;
    for (char_index, (byte_index, c)) in line.char_indices().enumerate() {
        if is_boundary(c) {
            if let Some((bs, cs)) = word_start.take() {
                word_candidates(&line[bs..byte_index], cs, out);
            }
        } else if word_start.is_none() {
            word_start = Some((byte_index, char_index));
        }
    }
    if let Some((bs, cs)) = word_start {
        word_candidates(&line[bs..], cs, out);
    }
}

/// Candidates of one boundary-delimited word starting at char `char_start`.
fn word_candidates<'a>(word: &'a str, char_start: usize, out: &mut impl FnMut(Candidate<'a>)) {
    if let Some(candidate) = url_in_word(word, char_start) {
        out(candidate);
        return;
    }
    if word.contains("://") {
        // A scheme inside a word (`xhttps://…`) is no URL, and the path after
        // it is part of that word, not a path of its own (TLINK-AREQ1).
        return;
    }
    let mut sub_start: Option<(usize, usize)> = None;
    let mut char_index = char_start;
    let mut iter = word.char_indices().peekable();
    while let Some((byte_index, c)) = iter.next() {
        if is_split(c) {
            if let Some((bs, cs)) = sub_start.take() {
                // `path(12)` / `path(12-20)`: keep the parenthesized location
                // with the path (§ "The annotation stage" lists `(line)` and
                // `(line-range)` suffixes).
                let rest = &word[byte_index..];
                if c == '(' {
                    if let Some(len) = paren_location_len(rest) {
                        let end = byte_index + len;
                        push_trimmed(&word[bs..end], cs, out);
                        // Skip the suffix's chars (all ASCII).
                        for _ in 1..len {
                            iter.next();
                        }
                        char_index += len;
                        continue;
                    }
                }
                push_trimmed(&word[bs..byte_index], cs, out);
            }
        } else if sub_start.is_none() {
            sub_start = Some((byte_index, char_index));
        }
        char_index += 1;
    }
    if let Some((bs, cs)) = sub_start {
        push_trimmed(&word[bs..], cs, out);
    }
}

/// Length in bytes of a `(digits)` or `(digits-digits)` suffix at the start of
/// `rest`, when one is there.
fn paren_location_len(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'(') {
        return None;
    }
    let mut i = 1;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > start
    };
    if !digits(&mut i) {
        return None;
    }
    if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
        if !digits(&mut i) {
            return None;
        }
    }
    if i < bytes.len() && bytes[i] == b')' {
        Some(i + 1)
    } else {
        None
    }
}

/// Push `sub` (starting at char `char_start`) after trimming markup and
/// trailing punctuation; nothing when nothing is left.
fn push_trimmed<'a>(sub: &'a str, char_start: usize, out: &mut impl FnMut(Candidate<'a>)) {
    let lead_chars = sub.chars().take_while(|c| is_leading_punct(*c)).count();
    let lead_bytes: usize = sub.chars().take(lead_chars).map(char::len_utf8).sum();
    let body = &sub[lead_bytes..];
    let trimmed = body.trim_end_matches(is_trailing_punct);
    if trimmed.is_empty() {
        return;
    }
    let start = char_start + lead_chars;
    out(Candidate {
        text: trimmed,
        char_start: start,
        char_end: start + trimmed.chars().count(),
        url: false,
    });
}

/// The URL a word holds, when the word (after leading quotes and brackets) is
/// an `http`/`https` URL. Trailing sentence punctuation is not part of it, and
/// a closing bracket is only when the URL opened one (TLINK-AREQ1).
fn url_in_word(word: &str, char_start: usize) -> Option<Candidate<'_>> {
    let lead_bytes =
        word.len() - word.trim_start_matches(['"', '\'', '`', '(', '[', '{', '<']).len();
    let body = &word[lead_bytes..];
    let lower_prefix = body.get(..8).map(str::to_ascii_lowercase).unwrap_or_default();
    let scheme_len = if lower_prefix.starts_with("https://") {
        8
    } else if lower_prefix.starts_with("http://") {
        7
    } else {
        return None;
    };
    let mut end = body.len();
    loop {
        let url = &body[..end];
        let Some(last) = url.chars().last() else {
            break;
        };
        let unbalanced = |open: char, close: char| {
            last == close && url.matches(close).count() > url.matches(open).count()
        };
        if matches!(
            last,
            '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | '`' | '*'
        ) || unbalanced('(', ')')
            || unbalanced('[', ']')
            || unbalanced('{', '}')
            || last == '>'
        {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    if end <= scheme_len {
        return None;
    }
    // Leading chars trimmed are ASCII, one char per byte.
    let start = char_start + lead_bytes;
    let text = &body[..end];
    Some(Candidate {
        text,
        char_start: start,
        char_end: start + text.chars().count(),
        url: true,
    })
}

/// A location cited after a path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Location {
    /// 1-based line.
    pub line: Option<u32>,
    /// 1-based column.
    pub col: Option<u32>,
}

/// Split a trailing location suffix (`:line`, `:line:col`, `(line)`,
/// `(line-range)`, `#Lline`) off a token. Returns the token without it.
pub fn split_location(token: &str) -> (&str, Location) {
    if let Some(open) = token.rfind('(') {
        if token.ends_with(')') && open > 0 {
            let inner = &token[open + 1..token.len() - 1];
            let first = inner.split('-').next().unwrap_or_default();
            if let Ok(line) = first.parse::<u32>() {
                return (
                    &token[..open],
                    Location {
                        line: Some(line),
                        col: None,
                    },
                );
            }
        }
    }
    if let Some(index) = token.rfind("#L") {
        if let Ok(line) = token[index + 2..].parse::<u32>() {
            if index > 0 {
                return (
                    &token[..index],
                    Location {
                        line: Some(line),
                        col: None,
                    },
                );
            }
        }
    }
    let mut parts = token.rsplitn(3, ':');
    let last = parts.next();
    let middle = parts.next();
    let head = parts.next();
    match (last, middle, head) {
        (Some(c), Some(l), Some(h)) if !h.is_empty() && is_digits(c) && is_digits(l) => (
            h,
            Location {
                line: l.parse().ok(),
                col: c.parse().ok(),
            },
        ),
        (Some(l), Some(_), _) if is_digits(l) => {
            let head = &token[..token.len() - l.len() - 1];
            if head.is_empty() {
                (token, Location::default())
            } else {
                (
                    head,
                    Location {
                        line: l.parse().ok(),
                        col: None,
                    },
                )
            }
        }
        _ => (token, Location::default()),
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Whether a token is shaped like a file path worth looking up: it has a
/// directory separator, or a bare name with an extension holding a letter.
pub fn looks_like_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('-') {
        return false;
    }
    if path.contains('/') {
        return true;
    }
    match path.rfind('.') {
        Some(dot) if dot > 0 => {
            let ext = &path[dot + 1..];
            !ext.is_empty() && ext.len() <= 10 && ext.bytes().any(|b| b.is_ascii_alphabetic())
        }
        _ => false,
    }
}

/// Normalize a relative path into `out`: `/` separators, `.` dropped, `..`
/// applied. Returns false when the path climbs above its start (it then
/// names nothing in the workspace) or is empty.
pub fn normalize_rel_into(path: &str, out: &mut String) -> bool {
    let start_len = out.len();
    let mut depth = 0usize;
    for segment in path.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                let cut = out[..out.len() - 1].rfind('/').map(|i| i + 1).unwrap_or(start_len);
                out.truncate(cut.max(start_len));
            }
            segment => {
                out.push_str(segment);
                out.push('/');
                depth += 1;
            }
        }
    }
    if out.len() == start_len {
        return false;
    }
    out.pop();
    true
}

/// `<NS>-REQ<n>` (or retired `<NS>-AREQ<n>`): a requirement id.
pub fn is_requirement_id(token: &str) -> bool {
    let Some((ns, n)) = token.rsplit_once("-REQ").or_else(|| token.rsplit_once("-AREQ")) else {
        return false;
    };
    let mut ns_bytes = ns.bytes();
    matches!(ns_bytes.next(), Some(b'A'..=b'Z'))
        && ns_bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
        && !ns.ends_with('-')
        && is_digits(n)
}

/// A milestone id (`ah-lib/specs/Milestones-Files.md` § "Milestone ID
/// Format"): zero or more uppercase prefixes ending in `-` (`IP-`, `CXP-EVM-`,
/// `M-S0L-`), then either uppercase letters, an optional `.`, digits and an
/// optional letter suffix (`M0`, `M17B`, `F.13`, `M0b`, `IP-M1`, `CLK1`), or,
/// after at least one prefix, digits and an optional letter suffix (`DEL-9`,
/// `CXP-EVM-6`, `YH-3a`).
pub fn is_milestone_id(token: &str) -> bool {
    // `-` cannot occur in the body, so every `-`-separated segment but the
    // last is a prefix: an uppercase letter, then uppercase letters and digits.
    let mut segments = token.split('-');
    let body = segments.next_back().unwrap_or_default();
    let mut prefixes = 0usize;
    for prefix in segments {
        let mut prefix_bytes = prefix.bytes();
        if !(matches!(prefix_bytes.next(), Some(b'A'..=b'Z'))
            && prefix_bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        {
            return false;
        }
        prefixes += 1;
    }
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_uppercase() {
        i += 1;
    }
    if i == 0 {
        // A numeric body (`DEL-9`) is valid only after a prefix.
        if prefixes == 0 {
            return false;
        }
    } else if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
    }
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return false;
    }
    if i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    i == bytes.len()
}

/// An issue id: the file stem of an issue file, `YYYY-MM-DD-<slug>`
/// (`ah-lib/specs/Issue-Files.md`).
pub fn is_issue_id(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.len() < 12 {
        return false;
    }
    let date_ok = bytes[..10].iter().enumerate().all(|(i, b)| match i {
        4 | 7 => *b == b'-',
        _ => b.is_ascii_digit(),
    });
    date_ok
        && bytes[10] == b'-'
        && bytes[11..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Whether `token` is a session id or a prefix of one in canonical UUID text
/// form (`8-4-4-4-12` hex digits): at least `min_digits` digits, and every `-`
/// exactly where the canonical form has one.
pub fn is_session_id_prefix(token: &str, min_digits: usize) -> bool {
    if token.len() > 36 {
        return false;
    }
    let mut digits = 0usize;
    for (i, b) in token.bytes().enumerate() {
        let dash_here = matches!(i, 8 | 13 | 18 | 23);
        if dash_here {
            if b != b'-' {
                return false;
            }
        } else if b.is_ascii_hexdigit() {
            digits += 1;
        } else {
            return false;
        }
    }
    digits >= min_digits && !token.ends_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(line: &str) -> Vec<&str> {
        let mut out = Vec::new();
        candidates(line, &mut out);
        out.iter().map(|c| c.text).collect()
    }

    #[test]
    fn words_split_on_glyphs_brackets_and_trim_punctuation() {
        assert_eq!(
            texts("⏺ Read(crates/ah-recorder/src/link_resolver.rs)"),
            vec!["Read", "crates/ah-recorder/src/link_resolver.rs"]
        );
        assert_eq!(
            texts("see CLK-AREQ5, M6. and abc1234:"),
            vec!["see", "CLK-AREQ5", "M6", "and", "abc1234"]
        );
        assert_eq!(texts("│ **src/lib.rs:12:3** │"), vec!["src/lib.rs:12:3"]);
        assert_eq!(
            texts("--manifest-path=crates/x/Cargo.toml"),
            vec!["--manifest-path", "crates/x/Cargo.toml"]
        );
        assert_eq!(
            texts("at src/x.rs(12-20) now"),
            vec!["at", "src/x.rs(12-20)", "now"]
        );
    }

    #[test]
    fn char_offsets_count_scalar_values() {
        let line = "日本 ⏺ src/lib.rs";
        let mut out = Vec::new();
        candidates(line, &mut out);
        let path = out.iter().find(|c| c.text == "src/lib.rs").unwrap();
        let chars: Vec<char> = line.chars().collect();
        assert_eq!(
            chars[path.char_start..path.char_end].iter().collect::<String>(),
            "src/lib.rs"
        );
    }

    #[test]
    fn urls_keep_their_paths_and_lose_trailing_punctuation() {
        let mut out = Vec::new();
        candidates(
            "see https://example.com/a/b.rs). And (https://en.wikipedia.org/wiki/Foo_(bar)).",
            &mut out,
        );
        let urls: Vec<&str> = out.iter().filter(|c| c.url).map(|c| c.text).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/a/b.rs",
                "https://en.wikipedia.org/wiki/Foo_(bar)"
            ]
        );
        // A scheme inside a word is not a URL, and nothing inside it is a token.
        assert_eq!(texts("xhttps://example.com/src/lib.rs"), Vec::<&str>::new());
        assert_eq!(texts("https://"), Vec::<&str>::new());
    }

    #[test]
    fn location_suffixes() {
        let loc = |line, col| Location { line, col };
        assert_eq!(
            split_location("src/a.rs:12:3"),
            ("src/a.rs", loc(Some(12), Some(3)))
        );
        assert_eq!(
            split_location("src/a.rs:12"),
            ("src/a.rs", loc(Some(12), None))
        );
        assert_eq!(
            split_location("src/a.rs(12-20)"),
            ("src/a.rs", loc(Some(12), None))
        );
        assert_eq!(
            split_location("src/a.rs#L7"),
            ("src/a.rs", loc(Some(7), None))
        );
        assert_eq!(split_location("host:name"), ("host:name", loc(None, None)));
        assert_eq!(split_location(":12"), (":12", loc(None, None)));
    }

    #[test]
    fn normalization() {
        let norm = |p: &str| {
            let mut out = String::new();
            normalize_rel_into(p, &mut out).then_some(out)
        };
        assert_eq!(norm("./a/./b/../c.rs").as_deref(), Some("a/c.rs"));
        assert_eq!(norm("a\\b.rs").as_deref(), Some("a/b.rs"));
        assert_eq!(norm("../x.rs"), None);
        assert_eq!(norm("./"), None);
    }

    #[test]
    fn shapes() {
        assert!(is_requirement_id("CLK-AREQ5"));
        assert!(is_requirement_id("TLINK-AREQ12"));
        assert!(!is_requirement_id("clk-AREQ5"));
        assert!(!is_requirement_id("CLK-AREQ"));
        for id in [
            "M0",
            "M17B",
            "F.13",
            "M0b",
            "IP-M1",
            "CLK1",
            "IP-1",
            "DEL-9",
            "CXP-EVM-6",
            "YH-3a",
            "M-S0L-12",
            "P0-M1",
        ] {
            assert!(is_milestone_id(id), "{id}");
        }
        for id in [
            "M", "m1", "1M", "9", "M1-", "-9", "DEL-.9", "Del-9", "M4-perf", "M1bb",
        ] {
            assert!(!is_milestone_id(id), "{id}");
        }
        assert!(is_issue_id("2026-09-26-review-run-hangs"));
        assert!(!is_issue_id("2026-09-26"));
        assert!(!is_issue_id("2026-9-26-x"));
        assert!(is_session_id_prefix("1b2c3d4e", 8));
        assert!(is_session_id_prefix("1b2c3d4e-5f6a", 8));
        assert!(!is_session_id_prefix("1b2c3d4", 8));
        assert!(!is_session_id_prefix("1b2c3d4e5f6a", 8));
        assert!(!is_session_id_prefix("1b2c3d4e-", 8));
        assert!(looks_like_path("Cargo.toml"));
        assert!(looks_like_path("src/x"));
        assert!(!looks_like_path("--foo"));
        assert!(!looks_like_path("v1.2"));
        assert!(!looks_like_path(".bashrc"));
    }

    #[test]
    fn requirement_ids_accept_req_and_legacy_areq() {
        assert!(is_requirement_id("CLK-REQ5"));
        assert!(is_requirement_id("FM-REQ39"));
        assert!(is_requirement_id("A-B-REQ12"));
        assert!(is_requirement_id("CLK-AREQ5"));
        assert!(!is_requirement_id("clk-REQ5"));
        assert!(!is_requirement_id("CLK-REQ"));
    }
}
