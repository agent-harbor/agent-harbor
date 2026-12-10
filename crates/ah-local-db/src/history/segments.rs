// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the history's full-text indexes hold for a record, and how a
//! session-index query is looked up in them, shared by the SQLite store
//! (`super::fts_segments`) and the PostgreSQL one (`super::pg_session_index`)
//! so that both answer a query the same way
//! (`specs/Encrypted-Chat-History-Database.md`, "The coding-session index
//! moves onto FTS5" and its sub-bullets).
//!
//! # Segments
//!
//! A record's text is indexed as a sequence of **segments**, each a range of
//! its turns ([`SegmentRange`]): the header segment holds the title and the
//! first [`HEADER_TURNS`] turns (a coding entry's metadata, linked pull
//! requests and URL list, which an append rewrites); every other segment
//! holds consecutive event turns, up to about [`SEGMENT_TARGET_BYTES`] of
//! text. Event turns never change once written, so a live append re-indexes
//! the small header segment and adds segments for its new turns only; it
//! never re-indexes the whole entry (up to 16 MiB).
//!
//! A segment's indexed text is derived from the record's payload alone
//! ([`render_segment`]), so the payload is the one copy of the text: the
//! SQLite tables are contentless and a segment is removed with FTS5's
//! `delete` command given the same values again. The derivation is part of
//! the index format ([`SEGMENT_FORMAT`]): a change to it must rebuild every
//! table from the payloads instead of deleting with values that no longer
//! match.
//!
//! Secrets are blanked from the indexed text, as the token rows the segments
//! replace blanked them (`chat_history::tokenize_words`): neither a secret
//! nor a fragment of one is a term of any index.
//!
//! # Text classes
//!
//! A search ranks from the index alone (`specs/Encrypted-Chat-History-Database.md`,
//! "Search ranks from the index"), so the word index tells apart the
//! [`TextClass`]es the ranking needs: a segment's words are indexed as one
//! row per class its turns hold ([`render_segment_words`]); the full-trigram
//! table keeps one row per segment ([`render_segment`]).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub use ah_domain_types::history_index_features::{HistoryIndexFeature, HistoryIndexFeatures};

use super::identifiers::{parts_stream, query_part_phrase};
use crate::chat_history::ChatTurn;
use crate::chat_history::session_index::{IndexedTurnKind, MatchTier};

/// The turns of the header segment: a coding entry's metadata, linked pull
/// requests and URL list (`chat_history::session_index::FIRST_EVENT_TURN`).
pub const HEADER_TURNS: usize = 3;

/// About how much text one event segment holds. A turn is never split, so a
/// segment of one long turn holds more.
pub const SEGMENT_TARGET_BYTES: usize = 64 * 1024;

/// The version of [`render_segment`]'s output. A store records the version
/// its tables were built with and rebuilds them when it differs.
/// Version 2 (2026-11-25): chat records and adapter conversations are
/// segments too, and the segment keys carry their source.
/// Version 3 (2026-11-26): the word table holds one row per text class of a
/// segment ([`render_segment_words`]).
pub const SEGMENT_FORMAT: u32 = 3;

/// The shortest query word the trigram indexes can look up, in characters.
pub const MIN_TRIGRAM_CHARS: usize = 3;

/// The most vocabulary terms one query word expands to
/// ([`HistoryIndexFeature::VocabularyTrigrams`]).
pub const MAX_VOCABULARY_EXPANSION: usize = 64;

/// The most vocabulary terms a did-you-mean lookup ranks: those sharing a
/// trigram with the word, in term order (both backends take the same ones).
pub const SUGGESTION_POOL: usize = 2_000;

/// The most did-you-mean suggestions a search returns.
pub const MAX_SUGGESTIONS: usize = 5;

/// The least trigram similarity a vocabulary term needs to be suggested.
pub const MIN_SUGGESTION_SIMILARITY: f32 = 0.3;

/// A range of a record's turns, `start..end`, that one segment indexes. The
/// header segment starts at turn 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SegmentRange {
    pub start: u32,
    pub end: u32,
}

impl SegmentRange {
    /// Whether this is the header segment (it carries the title).
    pub fn is_header(self) -> bool {
        self.start == 0
    }
}

/// The header segment of a record of `turns` turns. A record without turns
/// still has one: its title.
pub fn header_range(turns: usize) -> SegmentRange {
    SegmentRange {
        start: 0,
        end: u32::try_from(turns.min(HEADER_TURNS)).unwrap_or(u32::MAX),
    }
}

/// The event segments of `turns` from turn `from` on (at least
/// [`HEADER_TURNS`]): consecutive turns, a new segment once one holds
/// [`SEGMENT_TARGET_BYTES`].
pub fn event_ranges(turns: &[ChatTurn], from: usize) -> Vec<SegmentRange> {
    let from = from.max(HEADER_TURNS);
    let mut ranges = Vec::new();
    let mut start = from;
    let mut bytes = 0usize;
    for (index, turn) in turns.iter().enumerate().skip(from) {
        bytes += turn.content.len();
        if bytes >= SEGMENT_TARGET_BYTES {
            ranges.push(range(start, index + 1));
            start = index + 1;
            bytes = 0;
        }
    }
    if start < turns.len() {
        ranges.push(range(start, turns.len()));
    }
    ranges
}

/// Every segment of `turns`: the header, then the event segments.
pub fn all_ranges(turns: &[ChatTurn]) -> Vec<SegmentRange> {
    let mut ranges = vec![header_range(turns.len())];
    ranges.extend(event_ranges(turns, HEADER_TURNS));
    ranges
}

fn range(start: usize, end: usize) -> SegmentRange {
    SegmentRange {
        start: u32::try_from(start).unwrap_or(u32::MAX),
        end: u32::try_from(end).unwrap_or(u32::MAX),
    }
}

/// The values one segment is indexed with: the title (header segment only),
/// the body (its turns' text, secrets blanked, joined by blank lines) and the
/// identifier parts of both (empty without
/// [`HistoryIndexFeature::IdentifierParts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentText {
    pub title: String,
    pub body: String,
    pub parts: String,
}

/// The indexed values of `range` of a record with `title` and `turns`.
pub fn render_segment(
    title: &str,
    turns: &[ChatTurn],
    range: SegmentRange,
    features: HistoryIndexFeatures,
) -> SegmentText {
    let start = (range.start as usize).min(turns.len());
    let end = (range.end as usize).min(turns.len()).max(start);
    let body = turns[start..end]
        .iter()
        .map(|turn| turn.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let title = if range.is_header() { title } else { "" };
    render_text(title, &body, features)
}

/// The indexed values of a text with `title` and `body`: secrets blanked,
/// and the identifier parts of both with
/// [`HistoryIndexFeature::IdentifierParts`]. An adapter conversation is
/// indexed as one segment of this text (its title and its searchable body).
pub fn render_text(title: &str, body: &str, features: HistoryIndexFeatures) -> SegmentText {
    let body = ah_domain_types::secret_patterns::blank_secrets(body).into_owned();
    let title = ah_domain_types::secret_patterns::blank_secrets(title).into_owned();
    let parts = if features.identifier_parts {
        let title_parts = parts_stream(&title);
        let body_parts = parts_stream(&body);
        match (title_parts.is_empty(), body_parts.is_empty()) {
            (true, _) => body_parts,
            (false, true) => title_parts,
            (false, false) => format!("{title_parts}\n{body_parts}"),
        }
    } else {
        String::new()
    };
    SegmentText { title, body, parts }
}

/// The classes of a record's text that the ranking tells apart, from the
/// weakest to the strongest: the URL list, what the session observed (tool
/// output, logs), what it authored (the title, its metadata, messages,
/// thinking, tool calls) and what it created (pull requests). A turn's class
/// follows its kind's tier ([`IndexedTurnKind::tier`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextClass {
    Urls = 0,
    Observed = 1,
    Authored = 2,
    Created = 3,
}

impl TextClass {
    /// Every class, weakest first.
    pub const ALL: [Self; 4] = [Self::Urls, Self::Observed, Self::Authored, Self::Created];

    /// The class of a turn of `kind`.
    pub const fn of_kind(kind: IndexedTurnKind) -> Self {
        match kind.tier() {
            MatchTier::Created => Self::Created,
            MatchTier::Authored => Self::Authored,
            MatchTier::Observed | MatchTier::Scattered => {
                if matches!(kind, IndexedTurnKind::Urls) {
                    Self::Urls
                } else {
                    Self::Observed
                }
            }
        }
    }

    /// The class's number: its row's offset within a segment's word rows
    /// ([`word_rowid`]), and its bit in a [`ClassMask`].
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// The class of `code`, if it is one.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Urls),
            1 => Some(Self::Observed),
            2 => Some(Self::Authored),
            3 => Some(Self::Created),
            _ => None,
        }
    }

    /// The class's bit.
    pub const fn bit(self) -> ClassMask {
        1 << self.code()
    }

    /// The weight of a match in this class's text in a search's score
    /// (SDS-AREQ17, operator decision 2026-12-05;
    /// `specs/Encrypted-Chat-History-Database.md` § "One ranking for
    /// chat-history and coding-session search"): created 4, authored 2,
    /// observed 1, the URL list ½, so a session that wrote a pull request
    /// outranks one that only printed it. A chat's text is all authored.
    pub const fn weight(self) -> f64 {
        match self {
            Self::Created => 4.0,
            Self::Authored => 2.0,
            Self::Observed => 1.0,
            Self::Urls => 0.5,
        }
    }

    /// [`Self::weight`] as SQL over the code `expression` of a row's class
    /// (`rowid % 4` in the SQLite word table, `class` in PostgreSQL's
    /// `history_index_segments`).
    pub fn weight_sql(expression: &str) -> String {
        let arms: String = Self::ALL
            .into_iter()
            .map(|class| format!(" WHEN {} THEN {:.1}", class.code(), class.weight()))
            .collect();
        format!(
            "(CASE {expression}{arms} ELSE {:.1} END)",
            Self::Authored.weight()
        )
    }
}

/// A set of [`TextClass`]es, one bit per class.
pub type ClassMask = u8;

/// How many word-table rows one segment can have: one per [`TextClass`].
pub const WORD_ROWS_PER_SEGMENT: i64 = 4;

/// The rowid of the word-table row of `class` of segment `seg`. The word
/// table's rows of a segment are `seg * 4` to `seg * 4 + 3`, so its segment
/// is `rowid / 4` ([`WORD_ROW_SEGMENT`]) and its class `rowid % 4`.
pub fn word_rowid(seg: i64, class: TextClass) -> i64 {
    seg * WORD_ROWS_PER_SEGMENT + i64::from(class.code())
}

/// The SQL expression of a word-table row's segment (over its `rowid`).
pub const WORD_ROW_SEGMENT: &str = "rowid / 4";

/// The SQL expression of a word-table row's class code (over its `rowid`).
pub const WORD_ROW_CLASS: &str = "rowid % 4";

/// The word-table rows of `range` of a record with `title`, `turns` and
/// turn `kinds` (`chat_history::session_index`'s per-turn kinds, the role's
/// kind where the record states none): for each class some turn of the
/// range holds (the header's title counts as authored), the text of those
/// turns, rendered as [`render_text`] renders a segment, weakest class first.
/// Derived from the payload alone, as [`render_segment`] is, so a contentless
/// delete can give the same values again.
pub fn render_segment_words(
    title: &str,
    turns: &[ChatTurn],
    kinds: &[IndexedTurnKind],
    range: SegmentRange,
    features: HistoryIndexFeatures,
) -> Vec<(TextClass, SegmentText)> {
    let start = (range.start as usize).min(turns.len());
    let end = (range.end as usize).min(turns.len()).max(start);
    let mut bodies: [Vec<&str>; 4] = Default::default();
    for (index, turn) in turns.iter().enumerate().take(end).skip(start) {
        let kind = kinds.get(index).copied().unwrap_or(IndexedTurnKind::UserMessage);
        bodies[usize::from(TextClass::of_kind(kind).code())].push(turn.content.as_str());
    }
    let title = if range.is_header() { title } else { "" };
    TextClass::ALL
        .into_iter()
        .filter_map(|class| {
            let body = bodies[usize::from(class.code())].join("\n\n");
            let class_title = if class == TextClass::Authored {
                title
            } else {
                ""
            };
            (!body.is_empty() || !class_title.is_empty())
                .then(|| (class, render_text(class_title, &body, features)))
        })
        .collect()
}

/// The most bytes of text one PostgreSQL index row holds
/// (`history_index_segments`, migration `20261126001000_history_index_segments`).
/// PostgreSQL refuses a `tsvector` over 1 MiB
/// (<https://www.postgresql.org/docs/current/textsearch-limitations.html>);
/// a vector is at most about four times its text's bytes (a one-letter word,
/// its separator, its position and its entry), so a row of 64 KiB stays far
/// below the limit whatever the text, and the URL list (up to 1 MiB) or a
/// long run of turns of one class spans several rows.
pub const PG_ROW_MAX_BYTES: usize = 64 * 1024;

/// `text` cut into pieces of at most `max` bytes, each ending at whitespace
/// where the text has some within the piece (so no word is cut), else at a
/// character boundary. Every byte of `text` is in exactly one piece, in
/// order; an empty text has none.
pub fn bounded_pieces(text: &str, max: usize) -> Vec<&str> {
    let max = max.max(4);
    let mut pieces = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if rest.len() <= max {
            pieces.push(rest);
            break;
        }
        let mut end = max;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let cut = rest[..end]
            .rfind(char::is_whitespace)
            .map(|at| at + rest[at..].chars().next().map_or(1, char::len_utf8))
            .filter(|at| *at > 0)
            .unwrap_or(end);
        pieces.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    pieces
}

/// The distinct words of `text` as the word tokenizer splits them (runs of
/// letters and digits), lowercased: what the vocabulary of
/// [`HistoryIndexFeature::VocabularyTrigrams`] holds. Words shorter than
/// [`MIN_TRIGRAM_CHARS`] have no trigram and are left out.
pub fn vocabulary_words(text: &str, into: &mut BTreeSet<String>) {
    for run in text.split(|c: char| !c.is_alphanumeric()) {
        if run.chars().count() >= MIN_TRIGRAM_CHARS && run.len() <= 64 {
            into.insert(run.chars().flat_map(char::to_lowercase).collect());
        }
    }
}

/// How one word of a session-index query is looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordProbe {
    /// The word, as the query plan holds it (lowercased, `_` and `-` kept).
    pub word: String,
    /// The word's identifier parts joined by spaces, when it has several and
    /// the store indexes [`HistoryIndexFeature::IdentifierParts`].
    pub part_phrase: Option<String>,
}

impl WordProbe {
    /// Whether the trigram indexes can look the word up.
    pub fn has_trigrams(&self) -> bool {
        self.word.chars().count() >= MIN_TRIGRAM_CHARS
    }

    /// The runs of letters and digits of the word: what a word index
    /// matches as a phrase.
    pub fn word_runs(&self) -> Vec<String> {
        runs(&self.word)
    }

    /// The runs of the identifier phrase, when there is one.
    pub fn part_runs(&self) -> Option<Vec<String>> {
        self.part_phrase.as_deref().map(runs)
    }
}

fn runs(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|run| !run.is_empty())
        .map(str::to_string)
        .collect()
}

/// The probes of a query: one per word of the query plan (`words`, the
/// tokenized, lowercased, distinct words of `raw`), each with its identifier
/// phrase from the word as typed in `raw` when the store indexes identifier
/// parts.
pub fn word_probes(raw: &str, words: &[String], features: HistoryIndexFeatures) -> Vec<WordProbe> {
    let typed: Vec<&str> = raw
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .map(|token| token.trim_matches(|c| c == '_' || c == '-'))
        .filter(|token| !token.is_empty())
        .collect();
    words
        .iter()
        .map(|word| {
            let part_phrase = features
                .identifier_parts
                .then(|| {
                    typed
                        .iter()
                        .find(|token| token.to_lowercase() == *word)
                        .and_then(|token| query_part_phrase(token))
                })
                .flatten()
                .filter(|phrase| phrase != word);
            WordProbe {
                word: word.clone(),
                part_phrase,
            }
        })
        .collect()
}

/// A part of a query the store cannot serve fully: the search answered the
/// rest and says so instead of returning a silently incomplete result
/// (`specs/Encrypted-Chat-History-Database.md`, "Index features are
/// configurable").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnservedQueryPart {
    /// The query word.
    pub part: String,
    /// The feature that would serve it.
    pub needs: HistoryIndexFeature,
    /// What the store did with it and what it cannot find.
    pub reason: String,
}

/// The parts of a query of `probes` that a store with `features` cannot
/// serve fully. Without [`HistoryIndexFeature::FullTrigrams`] a word of three
/// or more characters is found where it is a word (and, with the other
/// features, an identifier part or a substring of an indexed word), not
/// where it is only a substring of the text: inside a longer word, an
/// identifier or a path.
pub fn unserved_parts(
    probes: &[WordProbe],
    features: HistoryIndexFeatures,
) -> Vec<UnservedQueryPart> {
    if features.full_trigrams {
        return Vec::new();
    }
    let mut out = Vec::new();
    for probe in probes.iter().filter(|probe| probe.has_trigrams()) {
        let spans_words = probe.word_runs().len() > 1;
        if features.vocabulary_trigrams && !spans_words {
            continue;
        }
        let reason = if features.vocabulary_trigrams {
            format!(
                "`{}` spans several words; this store finds it where those words are adjacent, \
                 not as a substring that starts or ends inside a word (that needs full-trigrams)",
                probe.word
            )
        } else {
            format!(
                "this store matches `{}` as a whole (stemmed) word{}; occurrences inside longer \
                 words, identifiers and paths need vocabulary-trigrams (inside words) or \
                 full-trigrams (anywhere)",
                probe.word,
                if features.identifier_parts {
                    " and identifier part"
                } else {
                    ""
                }
            )
        };
        out.push(UnservedQueryPart {
            part: probe.word.clone(),
            needs: HistoryIndexFeature::FullTrigrams,
            reason,
        });
    }
    out
}

/// The distinct character trigrams of `word`.
pub fn trigrams(word: &str) -> BTreeSet<String> {
    let chars: Vec<char> = word.chars().collect();
    chars.windows(3).map(|window| window.iter().collect()).collect()
}

/// How alike two words are: the Jaccard similarity of their trigram sets.
pub fn trigram_similarity(a: &str, b: &str) -> f32 {
    let (a, b) = (trigrams(a), trigrams(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.intersection(&b).count();
    shared as f32 / (a.len() + b.len() - shared) as f32
}

/// The did-you-mean suggestions among `terms` for `word`: the most similar
/// first ([`trigram_similarity`], at least [`MIN_SUGGESTION_SIMILARITY`]),
/// ties by term, at most [`MAX_SUGGESTIONS`], never the word itself.
pub fn suggestions_for(word: &str, terms: impl IntoIterator<Item = String>) -> Vec<String> {
    ranked_suggestions(word, terms).into_iter().take(MAX_SUGGESTIONS).collect()
}

/// Every did-you-mean candidate among `terms` for `word`, in the order
/// [`suggestions_for`] ranks them, not cut to [`MAX_SUGGESTIONS`]: a store
/// takes the first [`MAX_SUGGESTIONS`] of them that an entry the search
/// reads still holds, so a vocabulary word no such entry holds (a deleted
/// session's, a chat's) neither is suggested nor takes a held word's place.
pub fn ranked_suggestions(word: &str, terms: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut scored: Vec<(f32, String)> = terms
        .into_iter()
        .filter(|term| term != word)
        .map(|term| (trigram_similarity(word, &term), term))
        .filter(|(score, _)| *score >= MIN_SUGGESTION_SIMILARITY)
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.dedup_by(|a, b| a.1 == b.1);
    scored.into_iter().map(|(_, term)| term).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_history::ChatRole;

    fn turn(text: &str) -> ChatTurn {
        ChatTurn {
            turn_index: 0,
            role: ChatRole::User,
            content: text.to_string(),
            created_at: None,
            model: None,
            citations: Vec::new(),
        }
    }

    #[test]
    fn the_header_and_event_segments_cover_every_turn_once() {
        let big = "x".repeat(SEGMENT_TARGET_BYTES);
        let turns: Vec<ChatTurn> =
            ["meta", "prs", "urls", "a", &big, "b", "c"].into_iter().map(turn).collect();
        let ranges = all_ranges(&turns);
        assert_eq!(
            ranges,
            [range(0, 3), range(3, 5), range(5, 7)],
            "the long turn closes its segment"
        );
        assert_eq!(event_ranges(&turns, 6), [range(6, 7)]);
        assert_eq!(
            all_ranges(&[]),
            [range(0, 0)],
            "a title-only record has a header"
        );
        assert_eq!(event_ranges(&turns[..2], 3), []);
    }

    #[test]
    fn a_segment_renders_from_its_turns_with_secrets_blanked() {
        let turns: Vec<ChatTurn> = [
            "meta",
            "prs",
            "urls",
            "call parseHTTPRequest with sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ]
        .into_iter()
        .map(turn)
        .collect();
        let header = render_segment(
            "Heron Notes",
            &turns,
            range(0, 3),
            HistoryIndexFeatures::ALL,
        );
        assert_eq!(header.title, "Heron Notes");
        assert_eq!(header.body, "meta\n\nprs\n\nurls");
        let event = render_segment(
            "Heron Notes",
            &turns,
            range(3, 4),
            HistoryIndexFeatures::ALL,
        );
        assert_eq!(event.title, "");
        assert!(event.body.starts_with("call parseHTTPRequest with"));
        assert!(!event.body.contains("sk-ant"), "{}", event.body);
        assert_eq!(event.parts, "parse http request");
        let plain = render_segment("t", &turns, range(3, 4), HistoryIndexFeatures::default());
        assert_eq!(plain.parts, "", "no parts without the feature");
    }

    #[test]
    fn a_segment_has_one_word_row_per_class_it_holds() {
        use IndexedTurnKind::{
            LinkedPullRequest, Metadata, PullRequestCall, ToolCall, ToolResult, Urls, UserMessage,
        };
        let turns: Vec<ChatTurn> = [
            "meta",
            "pr link",
            "https://example.invalid/x",
            "ask about walrusParser",
            "run the parser",
            "parser output",
            "gh pr create",
            "more output",
        ]
        .into_iter()
        .map(turn)
        .collect();
        let kinds = [
            Metadata,
            LinkedPullRequest,
            Urls,
            UserMessage,
            ToolCall,
            ToolResult,
            PullRequestCall,
            ToolResult,
        ];
        let header = render_segment_words(
            "Heron Notes",
            &turns,
            &kinds,
            range(0, 3),
            HistoryIndexFeatures::ALL,
        );
        let classes: Vec<TextClass> = header.iter().map(|(class, _)| *class).collect();
        assert_eq!(
            classes,
            [TextClass::Urls, TextClass::Authored, TextClass::Created]
        );
        assert_eq!(header[1].1.title, "Heron Notes", "the title is authored");
        assert_eq!(header[1].1.body, "meta");
        let events = render_segment_words(
            "Heron Notes",
            &turns,
            &kinds,
            range(3, 8),
            HistoryIndexFeatures::ALL,
        );
        let bodies: Vec<(TextClass, &str)> =
            events.iter().map(|(class, text)| (*class, text.body.as_str())).collect();
        assert_eq!(
            bodies,
            [
                (TextClass::Observed, "parser output\n\nmore output"),
                (
                    TextClass::Authored,
                    "ask about walrusParser\n\nrun the parser"
                ),
                (TextClass::Created, "gh pr create"),
            ]
        );
        assert!(events.iter().all(|(_, text)| text.title.is_empty()));
        assert_eq!(
            events[1].1.parts, "walrus parser",
            "parts follow their class"
        );
        // Every word of the segment is in exactly one of its rows.
        let whole = render_segment(
            "Heron Notes",
            &turns,
            range(3, 8),
            HistoryIndexFeatures::ALL,
        );
        let mut words: Vec<&str> = whole.body.split_whitespace().collect();
        let mut split: Vec<&str> =
            events.iter().flat_map(|(_, text)| text.body.split_whitespace()).collect();
        words.sort_unstable();
        split.sort_unstable();
        assert_eq!(words, split);
        assert_eq!(word_rowid(7, TextClass::Created), 31);
        assert_eq!(TextClass::from_code(3), Some(TextClass::Created));
        assert_eq!(TextClass::from_code(4), None);
    }

    #[test]
    fn bounded_pieces_cut_at_whitespace_and_keep_every_byte() {
        assert!(bounded_pieces("", 8).is_empty());
        assert_eq!(bounded_pieces("short", 8), ["short"]);
        assert_eq!(
            bounded_pieces("alpha beta gamma", 8),
            ["alpha ", "beta ", "gamma"]
        );
        assert_eq!(
            bounded_pieces("abcdefghij", 4),
            ["abcd", "efgh", "ij"],
            "no whitespace"
        );
        let text = "héron ".repeat(5000);
        let pieces = bounded_pieces(&text, 1000);
        assert!(pieces.iter().all(|piece| piece.len() <= 1000));
        assert!(
            pieces.iter().all(|piece| piece.ends_with(' ')),
            "no word is cut"
        );
        assert_eq!(pieces.concat(), text);
    }

    #[test]
    fn probes_carry_identifier_phrases_only_with_the_feature() {
        let words = crate::chat_history::tokenize_words("SessionArchive heron");
        let with = word_probes("SessionArchive heron", &words, HistoryIndexFeatures::ALL);
        assert_eq!(with[0].word, "sessionarchive");
        assert_eq!(with[0].part_phrase.as_deref(), Some("session archive"));
        assert_eq!(with[1].part_phrase, None);
        let without = word_probes(
            "SessionArchive heron",
            &words,
            HistoryIndexFeatures::default(),
        );
        assert_eq!(without[0].part_phrase, None);
        let snake = word_probes(
            "session_archive",
            &crate::chat_history::tokenize_words("session_archive"),
            HistoryIndexFeatures::ALL,
        );
        assert_eq!(snake[0].word_runs(), ["session", "archive"]);
    }

    #[test]
    fn unserved_parts_name_what_the_store_cannot_find() {
        let words = crate::chat_history::tokenize_words("igrat heron_log go");
        let probes = word_probes(
            "igrat heron_log go",
            &words,
            HistoryIndexFeatures::WORDS_ONLY,
        );
        assert!(unserved_parts(&probes, HistoryIndexFeatures::default()).is_empty());
        let words_only = unserved_parts(&probes, HistoryIndexFeatures::WORDS_ONLY);
        assert_eq!(
            words_only.iter().map(|part| part.part.as_str()).collect::<Vec<_>>(),
            ["igrat", "heron_log"],
            "a two-letter word has no trigram index to miss"
        );
        let vocabulary = HistoryIndexFeatures {
            vocabulary_trigrams: true,
            ..HistoryIndexFeatures::WORDS_ONLY
        };
        let with_vocabulary = unserved_parts(&probes, vocabulary);
        assert_eq!(with_vocabulary.len(), 1);
        assert_eq!(with_vocabulary[0].part, "heron_log");
        assert_eq!(with_vocabulary[0].needs, HistoryIndexFeature::FullTrigrams);
    }

    #[test]
    fn suggestions_rank_similar_vocabulary_terms() {
        let terms = ["walrus", "walruses", "heron", "parser", "wall"].map(str::to_string);
        assert_eq!(suggestions_for("walrsu", terms.clone()), ["walrus"]);
        assert_eq!(
            suggestions_for("walruse", terms.clone()),
            ["walruses", "walrus"]
        );
        assert!(suggestions_for("zzzz", terms.clone()).is_empty());
        assert!(!suggestions_for("heron", terms).contains(&"heron".to_string()));
    }

    #[test]
    fn ranked_suggestions_are_every_candidate_in_the_suggestion_order() {
        // Seven similar terms: the suggestions are the first five of the
        // ranked candidates, so a store that skips the ones no entry holds
        // still has the rest to offer.
        let terms: Vec<String> = (1..=7).map(|n| format!("walrus{n}")).collect();
        let ranked = ranked_suggestions("walrus", terms.clone());
        assert_eq!(ranked.len(), 7);
        assert_eq!(suggestions_for("walrus", terms), ranked[..MAX_SUGGESTIONS]);
        assert!(ranked_suggestions("zzzz", ["walrus".to_string()]).is_empty());
    }

    #[test]
    fn vocabulary_words_are_the_long_runs_lowercased() {
        let mut words = BTreeSet::new();
        vocabulary_words("Heron_LOG.txt at go", &mut words);
        assert_eq!(
            words.into_iter().collect::<Vec<_>>(),
            ["heron", "log", "txt"]
        );
    }
}
