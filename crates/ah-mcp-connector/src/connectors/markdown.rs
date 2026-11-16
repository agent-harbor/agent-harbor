// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Markdown rendering shared by the knowledge connectors (M6): the Google
//! Docs and Notion handlers turn a provider's structured document into
//! CommonMark with the GitHub table extension, so a document filed in the
//! workspace reads the same whichever system it came from.
//!
//! - Inline text is escaped by backslash, which CommonMark allows before any
//!   ASCII punctuation (<https://spec.commonmark.org/0.31.2/#backslash-escapes>),
//!   so a provider's literal `*`, `_` or `[` never becomes formatting.
//! - Emphasis wraps only the non-blank core of a run: CommonMark does not
//!   open emphasis before whitespace (`** x**` is literal), so leading and
//!   trailing spaces stay outside the markers.
//! - Tables are GitHub-flavoured pipe tables
//!   (<https://github.github.com/gfm/#tables-extension->), first row as the
//!   header, with `|` escaped inside cells.
//! - Suggested edits are CriticMarkup (<https://criticmarkup.com/spec.php>):
//!   `{++inserted++}` and `{--deleted--}`, which a reader sees as text and a
//!   CriticMarkup-aware renderer shows as a redline.

/// The punctuation [`escape`] backslash-escapes: every character that can
/// open inline formatting, a link, code, an HTML tag, an entity or a
/// CriticMarkup mark. `|` is escaped by [`table`] only, where it matters.
const ESCAPED: &[char] = &[
    '\\', '`', '*', '_', '[', ']', '<', '>', '#', '~', '&', '{', '}',
];

/// `text` with every formatting character escaped and line breaks inside a
/// run turned into spaces (a run is inline; the caller places blocks).
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' | '\r' | '\u{b}' => out.push(' '),
            c if ESCAPED.contains(&c) => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// How one run of text is formatted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Style<'a> {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    /// A link target; only `http`, `https` and `mailto` targets are kept, so
    /// a `javascript:` link in a source document is never rendered as one.
    pub link: Option<&'a str>,
}

/// Whether `url` is a link target [`styled`] keeps.
fn safe_link(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `text` rendered with `style`: the escaped text (or a code span), wrapped
/// in the emphasis markers, then the link, with any leading and trailing
/// whitespace kept outside every marker.
pub(crate) fn styled(text: &str, style: Style<'_>) -> String {
    let flattened: String = text.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
    let core = flattened.trim();
    if core.is_empty() {
        return flattened;
    }
    let start = flattened.find(core).unwrap_or(0);
    let (lead, trail) = (&flattened[..start], &flattened[start + core.len()..]);
    let mut inner = if style.code {
        code_span(core)
    } else {
        escape(core)
    };
    if style.strikethrough {
        inner = format!("~~{inner}~~");
    }
    if style.italic {
        inner = format!("*{inner}*");
    }
    if style.bold {
        inner = format!("**{inner}**");
    }
    if let Some(url) = style.link.filter(|url| safe_link(url)) {
        // `<…>` destinations may hold any character but `<`, `>` and a line
        // break (https://spec.commonmark.org/0.31.2/#link-destination).
        let url: String = url.trim().chars().filter(|c| *c != '<' && *c != '>').collect();
        inner = format!("[{inner}](<{url}>)");
    }
    format!("{lead}{inner}{trail}")
}

/// `text` as a code span, with a backtick fence longer than any backtick run
/// inside it (<https://spec.commonmark.org/0.31.2/#code-spans>).
fn code_span(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// A suggested insertion or deletion in CriticMarkup around already-rendered
/// inline `markdown`.
pub(crate) fn suggestion(markdown: &str, inserted: bool) -> String {
    if markdown.trim().is_empty() {
        return markdown.to_string();
    }
    if inserted {
        format!("{{++{markdown}++}}")
    } else {
        format!("{{--{markdown}--}}")
    }
}

/// A GitHub pipe table of already-rendered inline cells, the first row as
/// the header; rows shorter than the widest are padded with empty cells.
/// Empty when `rows` is empty.
pub(crate) fn table(rows: &[Vec<String>]) -> String {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return String::new();
    }
    let line = |cells: &[String]| {
        let mut parts: Vec<String> =
            cells.iter().map(|cell| cell.replace('\n', " ").replace('|', "\\|")).collect();
        parts.resize(width, String::new());
        format!("| {} |", parts.join(" | "))
    };
    let mut out = vec![line(&rows[0]), format!("|{}", " --- |".repeat(width))];
    out.extend(rows[1..].iter().map(|row| line(row)));
    out.join("\n")
}

/// Blocks joined by one blank line, each trimmed of trailing whitespace,
/// empty blocks dropped, with a single trailing newline (or empty).
pub(crate) fn join_blocks(blocks: &[String]) -> String {
    let kept: Vec<&str> = blocks
        .iter()
        .map(|block| block.trim_end())
        .filter(|block| !block.is_empty())
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_punctuation_is_escaped_and_never_formats() {
        assert_eq!(
            escape("2 * 3 = 6_x [a](b) <b>"),
            "2 \\* 3 = 6\\_x \\[a\\](b) \\<b\\>"
        );
        assert_eq!(escape("line\nbreak"), "line break");
        assert_eq!(escape("a\u{0}b"), "ab");
    }

    #[test]
    fn emphasis_wraps_only_the_core_and_links_are_filtered() {
        let bold = Style {
            bold: true,
            ..Style::default()
        };
        assert_eq!(styled(" Term ", bold), " **Term** ");
        assert_eq!(styled("   ", bold), "   ");
        let all = Style {
            bold: true,
            italic: true,
            strikethrough: true,
            code: false,
            link: Some("https://example.com/a b"),
        };
        // A link with whitespace is not kept.
        assert_eq!(styled("x", all), "***~~x~~***");
        let linked = Style {
            link: Some("https://example.com/msa"),
            ..Style::default()
        };
        assert_eq!(styled("MSA", linked), "[MSA](<https://example.com/msa>)");
        let script = Style {
            link: Some("javascript:alert(1)"),
            ..Style::default()
        };
        assert_eq!(styled("x", script), "x");
        let code = Style {
            code: true,
            ..Style::default()
        };
        assert_eq!(styled("a`b", code), "``a`b``");
        assert_eq!(styled("`x", code), "`` `x ``");
    }

    #[test]
    fn tables_and_suggestions_render() {
        let rows = vec![
            vec!["Clause".to_string(), "Owner".to_string()],
            vec!["Fees | caps".to_string()],
        ];
        assert_eq!(
            table(&rows),
            "| Clause | Owner |\n| --- | --- |\n| Fees \\| caps |  |"
        );
        assert_eq!(table(&[]), "");
        assert_eq!(suggestion("net 30", true), "{++net 30++}");
        assert_eq!(suggestion("net 60", false), "{--net 60--}");
        assert_eq!(suggestion(" ", true), " ");
        assert_eq!(
            join_blocks(&["# A  ".into(), String::new(), "b".into()]),
            "# A\n\nb\n"
        );
    }
}
