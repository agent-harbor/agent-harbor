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

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub use ah_domain_types::history_index_features::{HistoryIndexFeature, HistoryIndexFeatures};

use super::identifiers::{parts_stream, query_part_phrase};
use crate::chat_history::ChatTurn;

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
pub const SEGMENT_FORMAT: u32 = 2;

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
    scored.into_iter().take(MAX_SUGGESTIONS).map(|(_, term)| term).collect()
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
    fn vocabulary_words_are_the_long_runs_lowercased() {
        let mut words = BTreeSet::new();
        vocabulary_words("Heron_LOG.txt at go", &mut words);
        assert_eq!(
            words.into_iter().collect::<Vec<_>>(),
            ["heron", "log", "txt"]
        );
    }
}
