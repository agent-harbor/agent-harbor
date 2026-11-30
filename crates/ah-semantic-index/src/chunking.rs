// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Heading-aware chunking (SI-AREQ3 of `specs/Semantic-Index.md`, section
//! "Chunking").
//!
//! A document is split at its headings: every heading starts a chunk that runs
//! to the next heading of any level, and the text before the first heading is
//! a chunk of its own. Each chunk knows its [`Section`]: the heading text, the
//! anchor a Markdown renderer gives it, and the path of headings from the top
//! of the document down to it. A section longer than
//! [`ChunkConfig::chunk_size`] is cut into windows that overlap by
//! [`ChunkConfig::chunk_overlap`]; every window keeps the section.
//!
//! Sizes are counted in whitespace-separated words, an approximation of model
//! tokens that needs no tokenizer. The headings of Markdown (ATX `#` lines
//! outside code fences) and Org (`*` lines outside `#+BEGIN_`/`#+END_` blocks)
//! are recognised; any other text is one section-less run.

use crate::{Result, SemanticIndexError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// How documents are cut into chunks (`chunk_size` and `chunk_overlap` of the
/// `[semantic_index]` configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkConfig {
    /// Largest chunk, in words.
    pub chunk_size: usize,
    /// Words repeated at the start of a window from the end of the previous
    /// window of the same section.
    pub chunk_overlap: usize,
}

impl Default for ChunkConfig {
    fn default() -> Self {
        Self {
            chunk_size: 512,
            chunk_overlap: 64,
        }
    }
}

impl ChunkConfig {
    /// Check that windows advance: the size is positive and the overlap is
    /// smaller than it.
    ///
    /// # Errors
    ///
    /// The configuration would never advance through a long section.
    pub fn validate(&self) -> Result<()> {
        if self.chunk_size == 0 || self.chunk_overlap >= self.chunk_size {
            return Err(SemanticIndexError::Other(format!(
                "chunk_overlap ({}) must be smaller than a positive chunk_size ({})",
                self.chunk_overlap, self.chunk_size
            )));
        }
        Ok(())
    }
}

/// The section of a document a chunk belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    /// Heading text, as written (without the `#` or `*` marks).
    pub heading: String,
    /// Fragment identifier of the heading (`path#anchor`), see [`Anchors`].
    pub anchor: String,
    /// Headings from the top of the document down to this one, inclusive.
    pub heading_path: Vec<String>,
}

/// One piece of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// `None` for the text before the first heading.
    pub section: Option<Section>,
    /// The text, starting with the heading line for the first window of a
    /// section.
    pub text: String,
}

/// The markup a document is written in, from its file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Markup {
    Markdown,
    Org,
    /// No headings are recognised.
    Plain,
}

impl Markup {
    /// The markup of the file at `path`, by extension.
    pub fn of_path(path: &str) -> Self {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".md") || lower.ends_with(".markdown") {
            Markup::Markdown
        } else if lower.ends_with(".org") {
            Markup::Org
        } else {
            Markup::Plain
        }
    }
}

/// A heading line of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading<'a> {
    /// 1 for `#` or `*`.
    pub level: usize,
    pub text: &'a str,
    /// Byte offset of the start of the heading line.
    pub start: usize,
}

/// Every heading of `content`, in order. Lines inside Markdown code fences or
/// Org blocks are not headings.
pub fn headings(markup: Markup, content: &str) -> Vec<Heading<'_>> {
    let mut found = Vec::new();
    let mut fence: Option<&str> = None; // the fence that opened the block
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        match markup {
            Markup::Plain => return found,
            Markup::Markdown => {
                // A fence closes with the same character it opened with
                // (CommonMark §4.5: https://spec.commonmark.org/0.31.2/#fenced-code-blocks).
                let marker = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
                match (fence, marker) {
                    (None, Some(m)) => {
                        fence = Some(m);
                        continue;
                    }
                    (Some(open), Some(m)) if open == m => {
                        fence = None;
                        continue;
                    }
                    (Some(_), _) => continue,
                    (None, None) => {}
                }
                if let Some((level, text)) = atx_heading(line) {
                    found.push(Heading { level, text, start });
                }
            }
            Markup::Org => {
                // https://orgmode.org/manual/Blocks.html
                let upper = trimmed.to_ascii_uppercase();
                if upper.starts_with("#+BEGIN_") {
                    fence = Some("org");
                    continue;
                }
                if upper.starts_with("#+END_") {
                    fence = None;
                    continue;
                }
                if fence.is_some() {
                    continue;
                }
                if let Some((level, text)) = org_heading(line) {
                    found.push(Heading { level, text, start });
                }
            }
        }
    }
    found
}

/// `(level, text)` of a Markdown ATX heading line (`## Text`), else `None`.
/// https://spec.commonmark.org/0.31.2/#atx-headings
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_end();
    let level = line.bytes().take_while(|b| *b == b'#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let text = line[level..].strip_prefix([' ', '\t'])?;
    // An optional closing sequence of `#`s is not part of the text.
    let text = text.trim().trim_end_matches('#').trim_end();
    (!text.is_empty()).then_some((level, text))
}

/// `(level, text)` of an Org headline (`** Text`), else `None`. A `*` at the
/// start of a line followed by a space opens a headline.
/// https://orgmode.org/manual/Headlines.html
fn org_heading(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_end();
    let level = line.bytes().take_while(|b| *b == b'*').count();
    if level == 0 {
        return None;
    }
    let text = line[level..].strip_prefix(' ')?.trim();
    (!text.is_empty()).then_some((level, text))
}

/// The text of the section of `content` headed `heading`, from the heading
/// line up to the next heading of the same or a higher level (so its
/// subsections belong to it). `None` when no heading has that text.
pub fn section_text<'a>(markup: Markup, content: &'a str, heading: &str) -> Option<&'a str> {
    let all = headings(markup, content);
    let at = all.iter().position(|h| h.text == heading)?;
    let start = all[at].start;
    let end = all[at + 1..]
        .iter()
        .find(|h| h.level <= all[at].level)
        .map_or(content.len(), |h| h.start);
    Some(&content[start..end])
}

/// Anchors of the headings of one document, the way GitHub renders them, so
/// that `path#anchor` opens the section: lower-case, punctuation removed,
/// each space a hyphen, and a repeated anchor suffixed `-1`, `-2`, ...
/// (<https://github.com/Flet/github-slugger>). Link syntax counts by its
/// text, as it is rendered. Unicode marks other than letters and digits are
/// removed, a small difference from GitHub's set.
#[derive(Debug, Default)]
pub struct Anchors {
    seen: HashMap<String, usize>,
}

impl Anchors {
    /// The anchor of the next heading whose text is `heading`.
    pub fn next(&mut self, heading: &str) -> String {
        let base = slug(&rendered_text(heading));
        let count = self.seen.entry(base.clone()).or_insert(0);
        let anchor = if *count == 0 {
            base.clone()
        } else {
            format!("{base}-{count}")
        };
        *count += 1;
        // A suffixed anchor can collide with a later literal heading of the
        // same text ("a", "a", "a-1"); GitHub accepts that, and so do we.
        anchor
    }
}

fn slug(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == ' ')
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// `text` with Markdown link and image syntax replaced by the link text:
/// `[text](url)`, `![alt](url)` and `[text][ref]` become `text` or `alt`.
fn rendered_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let Some(close) = rest[open..].find(']').map(|c| open + c) else {
            break;
        };
        let after = &rest[close + 1..];
        let (closer, skip) = match after.chars().next() {
            Some('(') => (')', 1),
            Some('[') => (']', 1),
            _ => {
                out.push_str(&rest[..=close]);
                rest = after;
                continue;
            }
        };
        let Some(end) = after[skip..].find(closer) else {
            out.push_str(&rest[..=close]);
            rest = after;
            continue;
        };
        let before = rest[..open].strip_suffix('!').unwrap_or(&rest[..open]);
        out.push_str(before);
        out.push_str(&rest[open + 1..close]);
        rest = &after[skip + end + 1..];
    }
    out.push_str(rest);
    out
}

/// Cut `content` into chunks (see the module comment).
///
/// # Errors
///
/// `config` is invalid ([`ChunkConfig::validate`]).
pub fn chunk_document(markup: Markup, content: &str, config: &ChunkConfig) -> Result<Vec<Chunk>> {
    config.validate()?;
    let all = headings(markup, content);
    let mut chunks = Vec::new();
    let preamble_end = all.first().map_or(content.len(), |h| h.start);
    push_windows(&mut chunks, None, &content[..preamble_end], config);

    let mut anchors = Anchors::default();
    // (level, heading) of the open headings above the current one.
    let mut path: Vec<(usize, &str)> = Vec::new();
    for (i, h) in all.iter().enumerate() {
        while path.last().is_some_and(|(level, _)| *level >= h.level) {
            path.pop();
        }
        path.push((h.level, h.text));
        let end = all.get(i + 1).map_or(content.len(), |next| next.start);
        let section = Section {
            heading: h.text.to_string(),
            anchor: anchors.next(h.text),
            heading_path: path.iter().map(|(_, t)| t.to_string()).collect(),
        };
        push_windows(&mut chunks, Some(section), &content[h.start..end], config);
    }
    Ok(chunks)
}

/// Append `text` as one chunk, or as overlapping windows when it is longer
/// than the chunk size. Blank text adds nothing. Windows are slices of the
/// original text between word boundaries, so whitespace inside a window is
/// kept as written.
fn push_windows(
    chunks: &mut Vec<Chunk>,
    section: Option<Section>,
    text: &str,
    config: &ChunkConfig,
) {
    if text.trim().is_empty() {
        return;
    }
    let words: Vec<(usize, usize)> = word_spans(text);
    if words.len() <= config.chunk_size {
        chunks.push(Chunk {
            section,
            text: text.to_string(),
        });
        return;
    }
    let step = config.chunk_size - config.chunk_overlap;
    let mut first = 0;
    loop {
        let last = (first + config.chunk_size).min(words.len()) - 1;
        chunks.push(Chunk {
            section: section.clone(),
            text: text[words[first].0..words[last].1].to_string(),
        });
        if last + 1 == words.len() {
            break;
        }
        first += step;
    }
}

/// Byte ranges of the whitespace-separated words of `text`.
fn word_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(s)) => {
                spans.push((s, i));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        spans.push((s, text.len()));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(markup: Markup, text: &str) -> Vec<Chunk> {
        chunk_document(markup, text, &ChunkConfig::default()).unwrap()
    }

    #[test]
    fn every_heading_starts_a_chunk_with_its_path() {
        let md = "intro\n# Top\nt\n## A\na\n### A1\na1\n## B\nb\n";
        let c = chunks(Markup::Markdown, md);
        let paths: Vec<Option<Vec<String>>> =
            c.iter().map(|c| c.section.as_ref().map(|s| s.heading_path.clone())).collect();
        let p = |v: &[&str]| Some(v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            paths,
            vec![
                None,
                p(&["Top"]),
                p(&["Top", "A"]),
                p(&["Top", "A", "A1"]),
                p(&["Top", "B"])
            ]
        );
        assert_eq!(c[0].text, "intro\n");
        assert_eq!(
            c[2].text, "## A\na\n",
            "a chunk ends at the next heading of any level"
        );
        // The chunks cover the document exactly.
        assert_eq!(c.iter().map(|c| c.text.as_str()).collect::<String>(), md);
    }

    #[test]
    fn fenced_and_block_lines_are_not_headings() {
        let md = "# A\n```sh\n# not a heading\n~~~\n# still code\n```\n# B\n";
        let h: Vec<&str> = headings(Markup::Markdown, md).iter().map(|h| h.text).collect();
        assert_eq!(h, ["A", "B"], "a ``` fence is not closed by ~~~");
        let org = "* A\n#+BEGIN_SRC sh\n* not a headline\n#+END_SRC\n** B\n*bold* text\n";
        let h: Vec<(usize, &str)> =
            headings(Markup::Org, org).iter().map(|h| (h.level, h.text)).collect();
        assert_eq!(h, [(1, "A"), (2, "B")]);
        assert!(headings(Markup::Plain, "# looks like one\n").is_empty());
    }

    #[test]
    fn atx_headings_follow_commonmark() {
        assert_eq!(atx_heading("## Title ##\n"), Some((2, "Title")));
        assert_eq!(atx_heading("#hashtag\n"), None);
        assert_eq!(atx_heading("####### seven\n"), None);
        assert_eq!(atx_heading("#   \n"), None);
    }

    #[test]
    fn anchors_match_github() {
        let mut a = Anchors::default();
        // The two anchors this repository's specs link to.
        assert_eq!(
            a.next("SI-AREQ5: Retrieval quality is measured against our own specs"),
            "si-areq5-retrieval-quality-is-measured-against-our-own-specs"
        );
        assert_eq!(
            a.next("CET-AREQ1: SIP-protected shells are handled `[status:approved]`"),
            "cet-areq1-sip-protected-shells-are-handled-statusapproved"
        );
        assert_eq!(a.next("A — B"), "a--b", "each space becomes a hyphen");
        assert_eq!(a.next("See [the spec](Other.md#x) now"), "see-the-spec-now");
        assert_eq!(a.next("Über `snake_case`"), "über-snake_case");
        let mut d = Anchors::default();
        assert_eq!(
            [d.next("Notes"), d.next("Notes"), d.next("notes")],
            ["notes", "notes-1", "notes-2"]
        );
    }

    #[test]
    fn long_sections_split_into_overlapping_windows_that_keep_the_section() {
        let body: String = (0..25).map(|i| format!("w{i} ")).collect();
        let md = format!("## Long\n{body}");
        let config = ChunkConfig {
            chunk_size: 10,
            chunk_overlap: 3,
        };
        let c = chunk_document(Markup::Markdown, &md, &config).unwrap();
        assert!(c.iter().all(|c| c.section.as_ref().unwrap().anchor == "long"));
        let words: Vec<Vec<&str>> = c.iter().map(|c| c.text.split_whitespace().collect()).collect();
        assert!(words.iter().all(|w| w.len() <= 10));
        assert_eq!(
            words[0][0], "##",
            "the first window starts with the heading"
        );
        for pair in words.windows(2) {
            assert_eq!(
                pair[0][pair[0].len() - 3..],
                pair[1][..3],
                "windows overlap by three words"
            );
        }
        assert_eq!(
            *words.last().unwrap().last().unwrap(),
            "w24",
            "nothing is dropped at the end"
        );
    }

    #[test]
    fn windows_cut_between_words_of_multibyte_text() {
        let md = format!("# ✓\n{}", "✓✓ é ".repeat(40));
        let config = ChunkConfig {
            chunk_size: 7,
            chunk_overlap: 2,
        };
        let c = chunk_document(Markup::Markdown, &md, &config).unwrap();
        assert!(c.len() > 5);
        assert!(c.iter().all(|c| c.text.split_whitespace().count() <= 7));
    }

    #[test]
    fn an_invalid_configuration_is_refused() {
        for (size, overlap) in [(0, 0), (8, 8), (8, 9)] {
            let config = ChunkConfig {
                chunk_size: size,
                chunk_overlap: overlap,
            };
            assert!(
                chunk_document(Markup::Plain, "text", &config).is_err(),
                "{size}/{overlap}"
            );
        }
    }

    #[test]
    fn blank_and_plain_documents() {
        assert!(chunks(Markup::Markdown, "  \n\n").is_empty());
        let c = chunks(Markup::Plain, "just text\n# not a heading");
        assert_eq!(c.len(), 1);
        assert!(c[0].section.is_none());
    }

    #[test]
    fn section_text_includes_subsections() {
        let md = "# T\n## A\na\n### A1\nsub\n## B\nb\n";
        assert_eq!(
            section_text(Markup::Markdown, md, "A"),
            Some("## A\na\n### A1\nsub\n")
        );
        assert_eq!(section_text(Markup::Markdown, md, "B"), Some("## B\nb\n"));
        assert_eq!(section_text(Markup::Markdown, md, "missing"), None);
    }
}
