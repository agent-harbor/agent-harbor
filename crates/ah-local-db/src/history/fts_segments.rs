// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The FTS5 segment index of `history.sqlite`: one kind of index for the
//! coding sessions, the chat history and the adapter conversations
//! (`specs/Encrypted-Chat-History-Database.md`, "The coding-session index
//! moves onto FTS5", operator decision 2026-11-25). It replaces the records'
//! `chat_session_tokens` rows and the conversations' `conversations_words`
//! and `conversations_subs` tables.
//!
//! A record is indexed as segments ([`super::segments`]): one row of
//! `history_segments` per segment, keyed by the record and the first turn it
//! covers, with the record's tenant (`org_id`) and source (`session-history`
//! for a coding session, `llm-chat-history` for a chat), whose rowid is the
//! segment's rowid in each FTS5 table. An adapter conversation is one
//! segment of its title and searchable body, keyed `conversation:<id>`,
//! tenant zero's, under its source:
//!
//! - `history_words` (always): `title`, `body` and `parts` (the identifier
//!   parts, empty without `identifier-parts`) under `porter unicode61
//!   remove_diacritics 2`: stemmed words, phrases and short words. A segment
//!   has one row here per text class its turns hold
//!   ([`super::segments::render_segment_words`]), rowid `seg * 4 + class`,
//!   so a search ranks from which classes hold the query
//!   ([`super::fts_lookup`]);
//! - `history_subs` (`full-trigrams`): `title` and `body` under `trigram`:
//!   substrings anywhere;
//! - `history_vocab` and `history_vocab_subs` (`vocabulary-trigrams`): the
//!   distinct words of a tenant's segments and a `trigram` table over them,
//!   for substrings inside words and did-you-mean. The vocabulary is the
//!   words as typed (lowercased), not FTS5's stems (`fts5vocab`), because a
//!   substring of a stem is not a substring of the word (porter cuts the
//!   final `s` of `walrus`), and it is kept per tenant so a suggestion never
//!   names another tenant's word. It only grows: a word no segment holds any more expands
//!   a query to nothing.
//!
//! `history_words` and `history_subs` are **contentless** (`content=''`): the
//! text is kept once, in the record's `AHZ1` payload, and a segment is
//! removed with FTS5's `delete` command given its values again, rendered
//! from the payload ([`super::segments::render_segment`]). SQLCipher 4.5.3 is
//! SQLite 3.39.4, which has no `contentless_delete` (3.43). Every write that
//! changes a record's payload therefore removes the segments of the payload
//! it replaces first, in the same transaction, so a segment row always
//! names turns of the payload stored with it; a delete given other values
//! than the insert's would corrupt the index silently.
//!
//! The tables are created for the store's features; a change of features
//! rebuilds the affected tables ([`super::Fts5HistoryStore::apply_index_features`]).

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{AnyConnection, Row as _};

use super::query::fts_string;
use super::segments::{
    HistoryIndexFeatures, MAX_VOCABULARY_EXPANSION, SegmentRange, SegmentText, TextClass,
    WORD_ROW_SEGMENT, WordProbe, ranked_suggestions, render_segment, render_segment_words,
    trigrams, vocabulary_words, word_rowid,
};
use crate::chat_history::session_index::IndexedTurnKind;
use crate::chat_history::{ChatHistoryResult, ChatTurn};

/// The source of a coding session's segments.
pub(crate) const CODING_SOURCE: &str = ah_domain_types::conversation::SESSION_HISTORY_SOURCE;

/// The `history_meta` key recording the format and features the segment
/// tables were built with (`format=<n>;features=<canonical>`).
pub(crate) const META_SEGMENT_INDEX: &str = "segment-index";

/// The `history_meta` key holding the highest `history_vocab` id mirrored
/// into `history_vocab_subs`.
const META_VOCAB_MIRRORED: &str = "segment-vocab-mirrored";

/// Rows per multi-row vocabulary insert (two binds each).
const VOCAB_INSERT_CHUNK: usize = 400;

/// The segment table: always present. `format` is the segment format the
/// segment's word rows are in ([`super::segments::SEGMENT_FORMAT`], or the
/// previous one while a store is upgraded, `super::fts_segment_upgrade`);
/// every write states it.
pub(crate) const SEGMENTS_TABLE: &str = "CREATE TABLE IF NOT EXISTS history_segments (
        seg         INTEGER PRIMARY KEY,
        session_id  TEXT NOT NULL,
        org_id      TEXT NOT NULL,
        source      TEXT NOT NULL,
        turn_start  INTEGER NOT NULL,
        turn_end    INTEGER NOT NULL,
        format      INTEGER NOT NULL DEFAULT 3,
        UNIQUE (session_id, turn_start)
    )";

/// The tenant's segments of a source, for the candidate joins.
pub(crate) const SEGMENTS_INDEX: &str = "CREATE INDEX IF NOT EXISTS idx_history_segments_org
        ON history_segments (org_id, source, session_id)";

/// The word table.
pub(crate) const WORDS_TABLE: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS history_words USING fts5(
        title, body, parts,
        content = '',
        tokenize = 'porter unicode61 remove_diacritics 2'
    )";

/// The full-trigram table (`full-trigrams`).
pub(crate) const SUBS_TABLE: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS history_subs USING fts5(
        title, body,
        content = '',
        tokenize = 'trigram'
    )";

/// The vocabulary (`vocabulary-trigrams`).
pub(crate) const VOCAB_TABLES: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS history_vocab (
        id      INTEGER PRIMARY KEY,
        org_id  TEXT NOT NULL,
        term    TEXT NOT NULL,
        UNIQUE (org_id, term)
    )",
    "CREATE VIRTUAL TABLE IF NOT EXISTS history_vocab_subs USING fts5(
        term,
        content = 'history_vocab', content_rowid = 'id',
        tokenize = 'trigram'
    )",
];

/// The statements that create the tables of `features`.
pub(crate) fn schema_for(features: HistoryIndexFeatures) -> Vec<&'static str> {
    let mut statements = vec![SEGMENTS_TABLE, SEGMENTS_INDEX, WORDS_TABLE];
    if features.full_trigrams {
        statements.push(SUBS_TABLE);
    }
    if features.vocabulary_trigrams {
        statements.extend(VOCAB_TABLES);
    }
    statements
}

/// The value [`META_SEGMENT_INDEX`] records for `features`.
pub(crate) fn meta_value(features: HistoryIndexFeatures) -> String {
    format!(
        "format={};features={}",
        super::segments::SEGMENT_FORMAT,
        features.to_canonical()
    )
}

/// The format and features a [`META_SEGMENT_INDEX`] value records; `None`
/// for a value this build cannot read.
pub(crate) fn parse_meta(value: &str) -> Option<(u32, HistoryIndexFeatures)> {
    let mut format = None;
    let mut features = None;
    for part in value.split(';') {
        if let Some(v) = part.strip_prefix("format=") {
            format = v.parse().ok();
        } else if let Some(v) = part.strip_prefix("features=") {
            features = HistoryIndexFeatures::parse_canonical(v).ok();
        }
    }
    Some((format?, features?))
}

/// The segments of `session_id`: rowid and turn range, in turn order.
pub(crate) async fn segment_rows(
    conn: &mut AnyConnection,
    session_id: &str,
) -> ChatHistoryResult<Vec<(i64, SegmentRange)>> {
    let rows = sqlx::query(
        "SELECT seg, turn_start, turn_end FROM history_segments WHERE session_id = ? \
         ORDER BY turn_start",
    )
    .bind(session_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|row| {
            let start: i64 = row.try_get("turn_start")?;
            let end: i64 = row.try_get("turn_end")?;
            Ok((
                row.try_get("seg")?,
                SegmentRange {
                    start: u32::try_from(start).unwrap_or(0),
                    end: u32::try_from(end).unwrap_or(0),
                },
            ))
        })
        .collect()
}

/// Insert the segment `seg` into the FTS5 tables of `features`: `words`
/// (its text per class) into the word table, `text` (its whole text) into
/// the full-trigram table.
async fn index_text(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    seg: i64,
    text: &SegmentText,
    words: &[(TextClass, SegmentText)],
) -> ChatHistoryResult<()> {
    insert_word_rows(conn, seg, words).await?;
    if features.full_trigrams {
        sqlx::query("INSERT INTO history_subs (rowid, title, body) VALUES (?, ?, ?)")
            .bind(seg)
            .bind(&text.title)
            .bind(&text.body)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Insert the word-table rows `words` (a segment's text per class) of the
/// segment `seg`.
pub(crate) async fn insert_word_rows(
    conn: &mut AnyConnection,
    seg: i64,
    words: &[(TextClass, SegmentText)],
) -> ChatHistoryResult<()> {
    for (class, row) in words {
        sqlx::query("INSERT INTO history_words (rowid, title, body, parts) VALUES (?, ?, ?, ?)")
            .bind(word_rowid(seg, *class))
            .bind(&row.title)
            .bind(&row.body)
            .bind(&row.parts)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Remove the segment `seg`, indexed with `text` and `words`
/// ([`index_text`]), from the FTS5 tables of `features` (FTS5's `delete`
/// command, <https://sqlite.org/fts5.html#the_delete_command>).
async fn unindex_text(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    seg: i64,
    text: &SegmentText,
    words: &[(TextClass, SegmentText)],
) -> ChatHistoryResult<()> {
    for (class, row) in words {
        sqlx::query(
            "INSERT INTO history_words (history_words, rowid, title, body, parts) \
             VALUES ('delete', ?, ?, ?, ?)",
        )
        .bind(word_rowid(seg, *class))
        .bind(&row.title)
        .bind(&row.body)
        .bind(&row.parts)
        .execute(&mut *conn)
        .await?;
    }
    if features.full_trigrams {
        sqlx::query(
            "INSERT INTO history_subs (history_subs, rowid, title, body) \
             VALUES ('delete', ?, ?, ?)",
        )
        .bind(seg)
        .bind(&text.title)
        .bind(&text.body)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Index the segments `ranges` of the record `session_id` (tenant `org_id`,
/// `source`) with `title`, `turns` and their `kinds`, the payload stored
/// with it. A range already indexed is left as it is. Returns how many
/// segments were added.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_segments(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    source: &str,
    title: &str,
    turns: &[ChatTurn],
    kinds: &[IndexedTurnKind],
    ranges: &[SegmentRange],
) -> ChatHistoryResult<usize> {
    // A range left as it is keeps its format: a record still in the previous
    // format is rebuilt first, so it is never split across the two.
    if super::fts_segment_upgrade::is_previous(conn, session_id).await? {
        super::fts_segment_upgrade::upgrade_record(conn, features, session_id, title, turns, kinds)
            .await?;
    }
    let mut added = 0usize;
    let mut vocabulary = BTreeSet::new();
    for range in ranges {
        let inserted = sqlx::query(
            "INSERT OR IGNORE INTO history_segments \
                 (session_id, org_id, source, turn_start, turn_end, format) \
                 VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(session_id)
        .bind(org_id)
        .bind(source)
        .bind(i64::from(range.start))
        .bind(i64::from(range.end))
        .bind(i64::from(super::segments::SEGMENT_FORMAT))
        .execute(&mut *conn)
        .await?;
        if inserted.rows_affected() == 0 {
            continue;
        }
        let seg: i64 =
            sqlx::query("SELECT seg FROM history_segments WHERE session_id = ? AND turn_start = ?")
                .bind(session_id)
                .bind(i64::from(range.start))
                .fetch_one(&mut *conn)
                .await?
                .try_get("seg")?;
        let text = render_segment(title, turns, *range, features);
        let words = render_segment_words(title, turns, kinds, *range, features);
        index_text(conn, features, seg, &text, &words).await?;
        if features.vocabulary_trigrams {
            vocabulary_words(&text.title, &mut vocabulary);
            vocabulary_words(&text.body, &mut vocabulary);
        }
        added += 1;
    }
    if features.vocabulary_trigrams && !vocabulary.is_empty() {
        add_vocabulary(conn, org_id, &vocabulary).await?;
    }
    Ok(added)
}

/// Remove the segments of `session_id` whose range `remove` selects, at most
/// `limit` of them, rendering their values from `title`, `turns` and their
/// `kinds`, the payload stored with them. Returns how many were removed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn delete_segments(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    session_id: &str,
    title: &str,
    turns: &[ChatTurn],
    kinds: &[IndexedTurnKind],
    remove: impl Fn(SegmentRange) -> bool,
    limit: usize,
) -> ChatHistoryResult<usize> {
    let rows = segment_rows(conn, session_id).await?;
    // A record still in the previous format: removing every one of its
    // segments needs no rebuild (its previous word rows are left for the
    // upgrade to drop, `super::fts_segment_upgrade`); removing some of them
    // rebuilds it first, so it is never split across the two formats.
    let mut previous = super::fts_segment_upgrade::is_previous(conn, session_id).await?;
    if previous {
        let all = limit >= rows.len() && rows.iter().all(|(_, range)| remove(*range));
        if !all {
            super::fts_segment_upgrade::upgrade_record(
                conn, features, session_id, title, turns, kinds,
            )
            .await?;
            previous = false;
        }
    }
    let mut removed = 0usize;
    for (seg, range) in rows {
        if removed >= limit {
            break;
        }
        if !remove(range) {
            continue;
        }
        let text = render_segment(title, turns, range, features);
        let words = if previous {
            // Its word rows are the previous table's: only the full-trigram
            // row, the same in both formats, is removed.
            Vec::new()
        } else {
            render_segment_words(title, turns, kinds, range, features)
        };
        unindex_text(conn, features, seg, &text, &words).await?;
        sqlx::query("DELETE FROM history_segments WHERE seg = ?")
            .bind(seg)
            .execute(&mut *conn)
            .await?;
        removed += 1;
    }
    Ok(removed)
}

/// Add `words` to the vocabulary of `org_id` and mirror the new ones into
/// its trigram table.
async fn add_vocabulary(
    conn: &mut AnyConnection,
    org_id: &str,
    words: &BTreeSet<String>,
) -> ChatHistoryResult<()> {
    let words: Vec<&String> = words.iter().collect();
    for chunk in words.chunks(VOCAB_INSERT_CHUNK) {
        let sql = format!(
            "INSERT OR IGNORE INTO history_vocab (org_id, term) VALUES {}",
            vec!["(?, ?)"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql);
        for word in chunk {
            query = query.bind(org_id).bind(word.as_str());
        }
        query.execute(&mut *conn).await?;
    }
    mirror_vocabulary(conn).await
}

/// Mirror every vocabulary row added since the last mirror into
/// `history_vocab_subs` (an external-content table over `history_vocab`,
/// which is only ever inserted into, so the rows past the recorded id are
/// exactly the new ones).
async fn mirror_vocabulary(conn: &mut AnyConnection) -> ChatHistoryResult<()> {
    let mirrored: i64 = sqlx::query("SELECT value FROM history_meta WHERE key = ?")
        .bind(META_VOCAB_MIRRORED)
        .fetch_optional(&mut *conn)
        .await?
        .and_then(|row| row.try_get::<String, _>("value").ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let top: Option<i64> = sqlx::query("SELECT MAX(id) AS top FROM history_vocab")
        .fetch_one(&mut *conn)
        .await?
        .try_get("top")?;
    let Some(top) = top.filter(|top| *top > mirrored) else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO history_vocab_subs (rowid, term) \
         SELECT id, term FROM history_vocab WHERE id > ? AND id <= ?",
    )
    .bind(mirrored)
    .bind(top)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO history_meta (key, value) VALUES (?, ?) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )
    .bind(META_VOCAB_MIRRORED)
    .bind(top.to_string())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Forget the vocabulary mirror's position (its tables were dropped).
pub(crate) async fn reset_vocabulary_mirror(conn: &mut AnyConnection) -> ChatHistoryResult<()> {
    sqlx::query("DELETE FROM history_meta WHERE key = ?")
        .bind(META_VOCAB_MIRRORED)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The vocabulary terms of `org_id` that hold `word` as a substring, at most
/// [`MAX_VOCABULARY_EXPANSION`], in term order.
async fn vocabulary_expansion(
    conn: &mut AnyConnection,
    org_id: &str,
    word: &str,
) -> ChatHistoryResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT term FROM history_vocab WHERE org_id = ? AND id IN \
             (SELECT rowid FROM history_vocab_subs WHERE history_vocab_subs MATCH ?) \
         ORDER BY term LIMIT ?",
    )
    .bind(org_id)
    .bind(fts_string(word))
    .bind(i64::try_from(MAX_VOCABULARY_EXPANSION).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|row| row.try_get::<String, _>("term").map_err(Into::into))
        .collect()
}

/// The word-index alternatives of `probe` (`expansion` being its vocabulary
/// terms where the lookup rule expands it): the word, each expansion term
/// and its identifier phrase, as an FTS5 `OR` expression. What decides which
/// text classes hold the word when a search ranks
/// ([`super::fts_lookup::ProbeRows`]).
pub(crate) fn word_alternatives(probe: &WordProbe, expansion: &[String]) -> String {
    let mut alternatives = vec![fts_string(&probe.word)];
    alternatives.extend(expansion.iter().map(|term| fts_string(term)));
    if let Some(phrase) = &probe.part_phrase {
        alternatives.push(fts_string(phrase));
    }
    alternatives.join(" OR ")
}

/// The vocabulary expansion `probe` gets under the lookup rule of
/// `features` (none unless the store has `vocabulary-trigrams` and not
/// `full-trigrams`, for a word of one run with a trigram).
pub(crate) async fn probe_expansion(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    probe: &WordProbe,
) -> ChatHistoryResult<Vec<String>> {
    if features.vocabulary_trigrams
        && !features.full_trigrams
        && probe.has_trigrams()
        && probe.word_runs().len() == 1
    {
        vocabulary_expansion(conn, org_id, &probe.word).await
    } else {
        Ok(Vec::new())
    }
}

/// Did-you-mean candidates for `word` from the vocabulary of `org_id`: the
/// terms sharing a trigram with it, ranked by similarity and not cut
/// ([`ranked_suggestions`]). The vocabulary only grows and holds the words
/// of every source, so the session search keeps only the first terms a
/// record it reads still holds (`fts_session_index::suggestions_for_unfound`).
pub(crate) async fn suggestions(
    conn: &mut AnyConnection,
    org_id: &str,
    word: &str,
) -> ChatHistoryResult<Vec<String>> {
    let grams = trigrams(word);
    if grams.is_empty() {
        return Ok(Vec::new());
    }
    let expression = grams.iter().map(|gram| fts_string(gram)).collect::<Vec<_>>().join(" OR ");
    let rows = sqlx::query(
        "SELECT term FROM history_vocab WHERE org_id = ? AND id IN \
             (SELECT rowid FROM history_vocab_subs WHERE history_vocab_subs MATCH ?) \
         ORDER BY term LIMIT ?",
    )
    .bind(org_id)
    .bind(expression)
    .bind(i64::try_from(super::segments::SUGGESTION_POOL).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?;
    let terms = rows
        .iter()
        .map(|row| row.try_get::<String, _>("term"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ranked_suggestions(word, terms))
}

/// The records (any tenant) whose segments hold `trigram`, for the
/// chat-history search's candidate rule over chat and coding sessions (every 3-gram
/// of every query word, as the token rows it replaces were looked up).
/// `None` without `full-trigrams`.
pub(crate) async fn trigram_sessions(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    trigram: &str,
) -> ChatHistoryResult<Option<BTreeSet<String>>> {
    if !features.full_trigrams {
        return Ok(None);
    }
    let rows = sqlx::query(
        "SELECT DISTINCT session_id FROM history_segments \
         WHERE source IN ('session-history', 'llm-chat-history') \
           AND seg IN (SELECT rowid FROM history_subs WHERE history_subs MATCH ?)",
    )
    .bind(fts_string(trigram))
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some(
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id"))
            .collect::<Result<_, _>>()?,
    ))
}

/// The records (any tenant) whose segments hold `word` as a word of the word
/// table: the chat-history search's word rule over coding sessions, and its
/// trigram rule's stand-in without `full-trigrams`. With `previous` (an
/// upgrade from the previous segment format is in progress), the previous
/// format's word table too, for the segments still in it
/// (`super::fts_segment_upgrade`); the caller reads both in one snapshot.
pub(crate) async fn word_sessions(
    conn: &mut AnyConnection,
    word: &str,
    previous: bool,
) -> ChatHistoryResult<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (table, segment, format) in word_tables(previous) {
        let rows = sqlx::query(&format!(
            "SELECT DISTINCT session_id FROM history_segments \
             WHERE source IN ('session-history', 'llm-chat-history') AND format = {format} \
               AND seg IN (SELECT {segment} FROM {table} WHERE {table} MATCH ?)"
        ))
        .bind(fts_string(word))
        .fetch_all(&mut *conn)
        .await?;
        for row in &rows {
            out.insert(row.try_get::<String, _>("session_id")?);
        }
    }
    Ok(out)
}

/// The weight of a segment's title against its body (and identifier parts)
/// in the word and trigram tables' `bm25()`: 3, the weight the decrypted
/// BM25 ranker gave a title.
pub(crate) const TITLE_BM25_WEIGHT: f64 = 3.0;

/// The weight of a substring-only match (the trigram table) against a word
/// match (the word table) in a record's score.
pub(crate) const SUBSTRING_SCORE_WEIGHT: f64 = 0.5;

/// Which records a search scores: those of `sources` (the
/// `history_segments.source` values), of the tenant `org_id` when given.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScoreScope<'a> {
    pub(crate) sources: &'a [&'a str],
    pub(crate) org_id: Option<&'a str>,
}

/// The scope of a chat-history search: chat and coding records, any tenant
/// (the store's own; `HistoryScope` applies above).
pub(crate) const CHAT_SEARCH_SCOPE: ScoreScope<'static> = ScoreScope {
    sources: &["session-history", "llm-chat-history"],
    org_id: None,
};

/// A table [`best_scores`] reads: its name, the SQL of a row's segment over
/// its `rowid`, the format of the segments it holds rows for (`None`: any),
/// and the SQL of a row's class weight over `m.rid` (its `rowid`).
struct ScoreTable {
    table: &'static str,
    segment: &'static str,
    format: Option<u32>,
    weight: String,
}

/// The word tables a search scores from ([`word_tables`]): the current one
/// weighs each row by its class ([`TextClass::weight`], the class is
/// `rowid % 4`); the previous format's rows carry no class and weigh as
/// authored text.
fn word_score_tables(previous: bool) -> Vec<ScoreTable> {
    word_tables(previous)
        .into_iter()
        .map(|(table, segment, format)| ScoreTable {
            table,
            segment,
            format: Some(format),
            weight: if table == "history_words" {
                TextClass::weight_sql(&format!(
                    "m.rid % {}",
                    super::segments::WORD_ROWS_PER_SEGMENT
                ))
            } else {
                format!("{:.1}", TextClass::Authored.weight())
            },
        })
        .collect()
}

/// Each record of `scope` whose segments hold `term`, with its best row's
/// FTS5 `bm25()` times the row's class weight, negated so that a higher
/// score is a better match (FTS5's `bm25()` is lower for a better one,
/// <https://www.sqlite.org/fts5.html#the_bm25_function>). The term is
/// quoted, so it matches as a phrase of the table's tokens: in the word
/// table its stemmed words, in the trigram table a contiguous substring. A
/// record's segments are in one format at a time, so a record is scored
/// from one word table.
async fn best_scores(
    conn: &mut AnyConnection,
    tables: &[ScoreTable],
    scope: ScoreScope<'_>,
    term: &str,
) -> ChatHistoryResult<BTreeMap<String, f64>> {
    let mut out: BTreeMap<String, f64> = BTreeMap::new();
    let sources = vec!["?"; scope.sources.len()].join(", ");
    let org_rule = if scope.org_id.is_some() {
        " AND s.org_id = ?"
    } else {
        ""
    };
    for ScoreTable {
        table,
        segment,
        format,
        weight,
    } in tables
    {
        let format_rule =
            format.map(|format| format!(" AND s.format = {format}")).unwrap_or_default();
        // `bm25()` runs only in a query over the FTS5 table itself, so the
        // matches are materialized before the join and the aggregate (a
        // flattened subquery fails with "unable to use function bm25 in the
        // requested context"; <https://www.sqlite.org/lang_with.html#materialization_hints>).
        let sql = format!(
            "WITH m AS MATERIALIZED (SELECT {segment} AS seg, rowid AS rid, \
                    bm25({table}, {TITLE_BM25_WEIGHT:.1}, 1.0, 1.0) AS rank \
                FROM {table} WHERE {table} MATCH ?) \
             SELECT s.session_id AS session_id, MIN(m.rank * {weight}) AS best \
             FROM m JOIN history_segments s ON s.seg = m.seg \
             WHERE s.source IN ({sources}){org_rule}{format_rule} \
             GROUP BY s.session_id"
        );
        let mut query = sqlx::query(&sql).bind(fts_string(term));
        for source in scope.sources {
            query = query.bind(*source);
        }
        if let Some(org_id) = scope.org_id {
            query = query.bind(org_id);
        }
        for row in &query.fetch_all(&mut *conn).await? {
            let id: String = row.try_get("session_id")?;
            let best: f64 = row.try_get("best")?;
            let score = -best;
            out.entry(id).and_modify(|kept| *kept = kept.max(score)).or_insert(score);
        }
    }
    Ok(out)
}

/// [`best_scores`] of `term` in the trigram table, which has no classes (a
/// row per segment), at the authored weight times
/// [`SUBSTRING_SCORE_WEIGHT`]: the records holding it as a substring. None
/// without `full-trigrams` or for a term under three characters, which the
/// trigram table cannot match.
async fn substring_scores(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    scope: ScoreScope<'_>,
    term: &str,
) -> ChatHistoryResult<BTreeMap<String, f64>> {
    if !features.full_trigrams || term.chars().count() < 3 {
        return Ok(BTreeMap::new());
    }
    let table = ScoreTable {
        table: "history_subs",
        segment: "rowid",
        format: None,
        weight: format!(
            "{:.1}",
            TextClass::Authored.weight() * SUBSTRING_SCORE_WEIGHT
        ),
    };
    best_scores(conn, &[table], scope, term).await
}

/// One query word's score in each record of `scope` that holds it: the
/// best class-weighted `bm25()` of the word tables, else (the record holds
/// it only inside longer words) of the trigram table at
/// [`SUBSTRING_SCORE_WEIGHT`] (`specs/Encrypted-Chat-History-Database.md`
/// § "One ranking for chat-history and coding-session search"). `previous`:
/// an upgrade from the previous segment format is in progress.
pub(crate) async fn word_scores(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    previous: bool,
    scope: ScoreScope<'_>,
    word: &str,
) -> ChatHistoryResult<BTreeMap<String, f64>> {
    let mut scores = best_scores(conn, &word_score_tables(previous), scope, word).await?;
    for (id, score) in substring_scores(conn, features, scope, word).await? {
        scores.entry(id).or_insert(score);
    }
    Ok(scores)
}

/// The word tables a read consults: the current one, its rows' segment (as
/// SQL over `rowid`) and the format of the segments it holds rows for, and
/// with `previous` the previous format's table (one row per segment).
fn word_tables(previous: bool) -> Vec<(&'static str, &'static str, u32)> {
    let mut tables = vec![(
        "history_words",
        WORD_ROW_SEGMENT,
        super::segments::SEGMENT_FORMAT,
    )];
    if previous {
        tables.push((
            super::fts_segment_upgrade::PREVIOUS_WORDS,
            "rowid",
            super::fts_segment_upgrade::PREVIOUS_FORMAT,
        ));
    }
    tables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recorded_format_round_trips() {
        for features in [
            HistoryIndexFeatures::WORDS_ONLY,
            HistoryIndexFeatures::default(),
            HistoryIndexFeatures::ALL,
        ] {
            assert_eq!(
                parse_meta(&meta_value(features)),
                Some((super::super::segments::SEGMENT_FORMAT, features))
            );
        }
        assert_eq!(parse_meta("garbage"), None);
        assert_eq!(parse_meta("format=1;features=words,typo"), None);
    }

    #[test]
    fn the_schema_follows_the_features() {
        let words_only = schema_for(HistoryIndexFeatures::WORDS_ONLY);
        assert!(words_only.iter().all(|s| !s.contains("history_subs") && !s.contains("vocab")));
        let all = schema_for(HistoryIndexFeatures::ALL);
        assert!(all.iter().any(|s| s.contains("history_subs USING fts5")));
        assert!(all.iter().any(|s| s.contains("history_vocab_subs USING fts5")));
    }
}

/// The `history_meta` key a rebuild in progress keeps its position in: the
/// last record id it indexed (`''` before the first). Present only while a
/// rebuild runs, so an interrupted rebuild resumes where it stopped.
const META_REBUILD_CURSOR: &str = "segment-index-rebuild-cursor";

/// The most records one rebuild transaction indexes.
const REBUILD_BATCH_RECORDS: i64 = 64;

/// About the most payload bytes one rebuild transaction indexes.
const REBUILD_BATCH_BYTES: usize = 4 * 1024 * 1024;

/// What bringing the segment index to its features did
/// ([`super::Fts5HistoryStore::apply_index_features`]). Never carries ids.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SegmentIndexReport {
    /// Whether the tables were rebuilt (or a rebuild resumed).
    pub rebuilt: bool,
    /// Records indexed by the rebuild.
    pub records: u64,
    /// Segments the rebuild wrote.
    pub segments: u64,
    /// Coding records whose token rows the rebuild removed (a store from
    /// before the segment index).
    pub token_rows_retired: u64,
    /// Whether the store is being upgraded from the previous segment format:
    /// it serves now, and its records are rebuilt by
    /// [`super::Fts5HistoryStore::finish_segment_upgrade`]
    /// (`super::fts_segment_upgrade`).
    pub upgrading: bool,
}

pub(crate) async fn meta_get(
    conn: &mut AnyConnection,
    key: &str,
) -> ChatHistoryResult<Option<String>> {
    Ok(sqlx::query("SELECT value FROM history_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(&mut *conn)
        .await?
        .map(|row| row.try_get::<String, _>("value"))
        .transpose()?)
}

pub(crate) async fn meta_set(
    conn: &mut AnyConnection,
    key: &str,
    value: &str,
) -> ChatHistoryResult<()> {
    sqlx::query(
        "INSERT INTO history_meta (key, value) VALUES (?, ?) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

impl super::Fts5HistoryStore {
    /// The index features the store's segment tables are built with.
    pub fn index_features(&self) -> HistoryIndexFeatures {
        *self.index_features.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set_index_features(&self, features: HistoryIndexFeatures) {
        *self.index_features.write().unwrap_or_else(std::sync::PoisonError::into_inner) = features;
    }

    /// Build the segment tables for `wanted` (`[history] index-features`),
    /// rebuilding them from the records' payloads when the store holds other
    /// features (`specs/Encrypted-Chat-History-Database.md`, "Index features
    /// are configurable": changing the setting rebuilds the affected index
    /// tables). The rebuild runs in transactions of a bounded size, leaves
    /// SQLite's writer free between them, and resumes where it stopped if it
    /// is interrupted.
    ///
    /// # Errors
    ///
    /// A database error, or a record whose payload does not decode.
    pub async fn apply_index_features(
        &self,
        wanted: HistoryIndexFeatures,
    ) -> ChatHistoryResult<SegmentIndexReport> {
        Box::pin(self.prepare_segment_index(Some(wanted))).await
    }

    /// Bring the segment tables to `wanted`, or to the features they record
    /// (`None`); see [`Self::apply_index_features`].
    pub(super) async fn prepare_segment_index(
        &self,
        wanted: Option<HistoryIndexFeatures>,
    ) -> ChatHistoryResult<SegmentIndexReport> {
        let (recorded, resuming, upgrading) = {
            let mut conn = self.pool.acquire().await?;
            let recorded = meta_get(&mut conn, META_SEGMENT_INDEX).await?;
            let resuming = meta_get(&mut conn, META_REBUILD_CURSOR).await?.is_some();
            let upgrading = super::fts_segment_upgrade::upgrade_open(&mut conn).await?;
            (
                recorded.as_deref().and_then(parse_meta),
                resuming,
                upgrading,
            )
        };
        let current = recorded
            .filter(|(format, _)| *format == super::segments::SEGMENT_FORMAT)
            .map(|(_, features)| features);
        let previous = recorded
            .filter(|(format, _)| *format == super::fts_segment_upgrade::PREVIOUS_FORMAT)
            .map(|(_, features)| features);
        // The previous segment format with the features wanted: served at
        // once, its records rebuilt in the background
        // (`super::fts_segment_upgrade`; spec "A segment-format upgrade keeps
        // search available").
        if let (Some(features), false) = (previous, resuming) {
            if wanted.is_none_or(|wanted| wanted == features) {
                let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
                let result = Box::pin(super::fts_segment_upgrade::begin_upgrade(
                    tx.conn(),
                    features,
                ))
                .await;
                tx.finish(result).await?;
                self.set_index_features(features);
                return Ok(SegmentIndexReport {
                    upgrading: true,
                    ..SegmentIndexReport::default()
                });
            }
        }
        match (current, resuming) {
            // A rebuild to the recorded features was interrupted: finish it
            // first, then honour `wanted`.
            (Some(features), true) => {
                {
                    // Begun by a build whose segments carried no format.
                    let mut conn = self.pool.acquire().await?;
                    super::fts_segment_upgrade::ensure_format_column(
                        &mut conn,
                        super::segments::SEGMENT_FORMAT,
                    )
                    .await?;
                }
                let mut report = Box::pin(self.reindex_records(features)).await?;
                if wanted.is_some_and(|wanted| wanted != features) {
                    let next =
                        Box::pin(self.rebuild_segment_tables(wanted.unwrap_or(features))).await?;
                    report.records += next.records;
                    report.segments += next.segments;
                    report.token_rows_retired += next.token_rows_retired;
                }
                Ok(report)
            }
            (Some(features), false) if wanted.is_none_or(|wanted| wanted == features) => {
                for statement in schema_for(features) {
                    sqlx::query(statement).execute(&self.pool).await?;
                }
                // A store written before segments carried their format holds
                // the current format only (an upgrade adds the column first).
                let mut conn = self.pool.acquire().await?;
                super::fts_segment_upgrade::ensure_format_column(
                    &mut conn,
                    super::segments::SEGMENT_FORMAT,
                )
                .await?;
                self.set_index_features(features);
                Ok(SegmentIndexReport {
                    upgrading,
                    ..SegmentIndexReport::default()
                })
            }
            // Other features, another format, or no segment index yet (a new
            // store, or one whose coding sessions still have token rows).
            (current, _) => {
                Box::pin(self.rebuild_segment_tables(wanted.or(current).unwrap_or_default())).await
            }
        }
    }

    /// Drop the segment tables, create them for `features` and index every
    /// coding record again ([`Self::reindex_records`]).
    async fn rebuild_segment_tables(
        &self,
        features: HistoryIndexFeatures,
    ) -> ChatHistoryResult<SegmentIndexReport> {
        let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(async {
            // The token rows and the conversations' external-content FTS5
            // tables the segments replace (operator decision 2026-11-25:
            // one kind of index for coding sessions and chat history).
            let legacy = legacy_token_records(tx.conn()).await?;
            super::fts_segment_upgrade::drop_previous_tables(tx.conn()).await?;
            for table in [
                "history_words",
                "history_subs",
                "history_vocab_subs",
                "history_vocab",
                "history_segments",
                "conversations_words",
                "conversations_subs",
                "chat_session_tokens",
            ] {
                sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
                    .execute(&mut *tx.conn())
                    .await?;
            }
            for statement in schema_for(features) {
                sqlx::query(statement).execute(&mut *tx.conn()).await?;
            }
            reset_vocabulary_mirror(tx.conn()).await?;
            meta_set(tx.conn(), META_SEGMENT_INDEX, &meta_value(features)).await?;
            meta_set(tx.conn(), META_REBUILD_CURSOR, "").await?;
            Ok(legacy)
        })
        .await;
        let legacy = tx.finish(result).await?;
        let mut report = Box::pin(self.reindex_records(features)).await?;
        report.rebuilt = true;
        report.token_rows_retired = legacy;
        Ok(report)
    }

    /// Index every record after the rebuild cursor, then every adapter
    /// conversation, in bounded transactions (each advances the cursor it
    /// reads, so two processes resuming at once take turns), then clear the
    /// cursor. The cursor is the last record id (`r:<id>`, or empty before
    /// the first) and then the last conversation's `seq` (`c:<seq>`).
    async fn reindex_records(
        &self,
        features: HistoryIndexFeatures,
    ) -> ChatHistoryResult<SegmentIndexReport> {
        let mut report = SegmentIndexReport {
            rebuilt: true,
            ..SegmentIndexReport::default()
        };
        // Writes that run while the rebuild does use the new features.
        self.set_index_features(features);
        loop {
            let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
            let result = Box::pin(async {
                let Some(cursor) = meta_get(tx.conn(), META_REBUILD_CURSOR).await? else {
                    return Ok(None);
                };
                let batch = match cursor.strip_prefix("c:") {
                    None => {
                        let after = cursor.strip_prefix("r:").unwrap_or(&cursor).to_string();
                        reindex_record_batch(tx.conn(), features, &after).await?
                    }
                    Some(seq) => {
                        let after: i64 = seq.parse().unwrap_or(0);
                        reindex_conversation_batch(tx.conn(), features, after).await?
                    }
                };
                match batch {
                    Some((next, batch)) => {
                        meta_set(tx.conn(), META_REBUILD_CURSOR, &next).await?;
                        Ok(Some(batch))
                    }
                    None => {
                        sqlx::query("DELETE FROM history_meta WHERE key = ?")
                            .bind(META_REBUILD_CURSOR)
                            .execute(&mut *tx.conn())
                            .await?;
                        Ok(None)
                    }
                }
            })
            .await;
            match tx.finish(result).await? {
                Some(batch) => {
                    report.records += batch.records;
                    report.segments += batch.segments;
                    if batch.records > 0 {
                        tokio::time::sleep(super::fts_session_index::SQLITE_WRITER_YIELD).await;
                    }
                }
                None => break,
            }
        }
        Ok(report)
    }
}

/// How many records held token rows before a rebuild drops the table: the
/// records of a store from before the segment index. 0 when there is none.
async fn legacy_token_records(conn: &mut AnyConnection) -> ChatHistoryResult<u64> {
    let exists = sqlx::query(
        "SELECT 1 AS one FROM sqlite_master WHERE type = 'table' AND name = 'chat_session_tokens'",
    )
    .fetch_optional(&mut *conn)
    .await?
    .is_some();
    if !exists {
        return Ok(0);
    }
    let count: i64 = sqlx::query("SELECT COUNT(DISTINCT session_id) AS n FROM chat_session_tokens")
        .fetch_one(&mut *conn)
        .await?
        .try_get("n")?;
    Ok(u64::try_from(count).unwrap_or(0))
}

/// One rebuild batch of records after `after`: the next cursor and what it
/// did; `Some` with the conversations' first cursor once the records are
/// done.
async fn reindex_record_batch(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    after: &str,
) -> ChatHistoryResult<Option<(String, SegmentIndexReport)>> {
    let rows = sqlx::query(
        "SELECT session_id, org_id, session_kind, payload_frame FROM chat_sessions \
         WHERE session_id > ? ORDER BY session_id LIMIT ?",
    )
    .bind(after)
    .bind(REBUILD_BATCH_RECORDS)
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(Some(("c:0".to_string(), SegmentIndexReport::default())));
    }
    let mut bytes = 0usize;
    let mut last = after.to_string();
    let mut batch = SegmentIndexReport::default();
    for row in &rows {
        let session_id: String = row.try_get("session_id")?;
        let org_id: String = row.try_get("org_id")?;
        let kind: Option<String> = row.try_get("session_kind")?;
        let frame: Vec<u8> = row.try_get("payload_frame")?;
        let json = crate::chat_history::decompress_framed(&frame)?;
        bytes += json.len();
        let payload: crate::chat_history::ChatConversationPayload = serde_json::from_slice(&json)?;
        batch.segments += insert_segments(
            conn,
            features,
            &org_id,
            &session_id,
            record_source(kind.as_deref()),
            &payload.title,
            &payload.turns,
            &crate::chat_history::session_index::payload_turn_kinds(&payload),
            &super::segments::all_ranges(&payload.turns),
        )
        .await? as u64;
        batch.records += 1;
        last = session_id;
        if bytes >= REBUILD_BATCH_BYTES {
            break;
        }
    }
    Ok(Some((format!("r:{last}"), batch)))
}

/// One rebuild batch of adapter conversations after `seq`; `None` once they
/// are done.
async fn reindex_conversation_batch(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    after: i64,
) -> ChatHistoryResult<Option<(String, SegmentIndexReport)>> {
    let rows = sqlx::query(
        "SELECT seq, id, source, title, body FROM conversations WHERE seq > ? \
         ORDER BY seq LIMIT ?",
    )
    .bind(after)
    .bind(REBUILD_BATCH_RECORDS)
    .fetch_all(&mut *conn)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut bytes = 0usize;
    let mut last = after;
    let mut batch = SegmentIndexReport::default();
    for row in &rows {
        let id: String = row.try_get("id")?;
        let source: String = row.try_get("source")?;
        let title: String = row.try_get("title")?;
        let body: String = row.try_get("body")?;
        bytes += body.len();
        index_conversation(conn, features, &id, &source, &title, &body).await?;
        batch.segments += 1;
        batch.records += 1;
        last = row.try_get("seq")?;
        if bytes >= REBUILD_BATCH_BYTES {
            break;
        }
    }
    Ok(Some((format!("c:{last}"), batch)))
}

/// The source a record's segments are filed under: `session-history` for a
/// coding session, `llm-chat-history` for a chat.
pub(crate) fn record_source(session_kind: Option<&str>) -> &'static str {
    match session_kind {
        Some("coding") => CODING_SOURCE,
        _ => ah_domain_types::conversation::LLM_CHAT_HISTORY_SOURCE,
    }
}

/// The segment key of an adapter conversation: its id under a prefix no
/// record id has, so a conversation and a record never share a key.
fn conversation_key(id: &str) -> String {
    format!("{CONVERSATION_KEY_PREFIX}{id}")
}

/// The prefix of an adapter conversation's segment key.
const CONVERSATION_KEY_PREFIX: &str = "conversation:";

/// The adapter conversation id a segment key names, if it names one.
pub(crate) fn conversation_id_of_key(key: &str) -> Option<&str> {
    key.strip_prefix(CONVERSATION_KEY_PREFIX)
}

/// Index the adapter conversation `id` (`source`, tenant zero's) as one
/// segment of `title` and `body` (its searchable body, as `conversations`
/// stores it).
pub(crate) async fn index_conversation(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    id: &str,
    source: &str,
    title: &str,
    body: &str,
) -> ChatHistoryResult<()> {
    let key = conversation_key(id);
    sqlx::query(
        "INSERT OR IGNORE INTO history_segments \
             (session_id, org_id, source, turn_start, turn_end, format) \
             VALUES (?, ?, ?, 0, 0, ?)",
    )
    .bind(&key)
    .bind(crate::DEFAULT_TENANT_ID)
    .bind(source)
    .bind(i64::from(super::segments::SEGMENT_FORMAT))
    .execute(&mut *conn)
    .await?;
    let seg: i64 =
        sqlx::query("SELECT seg FROM history_segments WHERE session_id = ? AND turn_start = 0")
            .bind(&key)
            .fetch_one(&mut *conn)
            .await?
            .try_get("seg")?;
    let text = super::segments::render_text(title, body, features);
    let words = [(TextClass::Authored, text.clone())];
    index_text(conn, features, seg, &text, &words).await?;
    if features.vocabulary_trigrams {
        let mut vocabulary = BTreeSet::new();
        vocabulary_words(&text.title, &mut vocabulary);
        vocabulary_words(&text.body, &mut vocabulary);
        if !vocabulary.is_empty() {
            add_vocabulary(conn, crate::DEFAULT_TENANT_ID, &vocabulary).await?;
        }
    }
    Ok(())
}

/// Remove the segment of the adapter conversation `id`, indexed with
/// `title` and `body`; nothing when it has none.
pub(crate) async fn drop_conversation(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    id: &str,
    title: &str,
    body: &str,
) -> ChatHistoryResult<()> {
    let key = conversation_key(id);
    // Its one segment goes whole, so one still in the previous format is not
    // rebuilt first: only its full-trigram row, the same in both formats, is
    // removed (`super::fts_segment_upgrade`).
    let previous = super::fts_segment_upgrade::is_previous(conn, &key).await?;
    for (seg, _) in segment_rows(conn, &key).await? {
        let text = super::segments::render_text(title, body, features);
        let words = if previous {
            Vec::new()
        } else {
            vec![(TextClass::Authored, text.clone())]
        };
        unindex_text(conn, features, seg, &text, &words).await?;
        sqlx::query("DELETE FROM history_segments WHERE seg = ?")
            .bind(seg)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The adapter conversations of `sources` whose segment matches
/// `words_expression` in the word table or, when given,
/// `substring_expression` in the full-trigram table (absent without
/// `full-trigrams`): the narrowing of the conversation model's search.
pub(crate) async fn conversation_candidates(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    sources: &[String],
    words_expression: &str,
    substring_expression: Option<&str>,
) -> ChatHistoryResult<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    // One snapshot for every table read, so a batch of an upgrade from the
    // previous format that commits meanwhile hides no conversation from
    // both (`super::fts_segment_upgrade`).
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    let previous = super::fts_segment_upgrade::upgrade_open(&mut tx).await?;
    // The word tables, each over the segments of its format (a word-table
    // row's segment is `rowid / 4` in the current format, its rowid in the
    // previous one); the full-trigram table is the same in both formats,
    // one row per segment.
    let mut lookups: Vec<(String, &str)> = word_tables(previous)
        .into_iter()
        .map(|(table, segment, format)| {
            (
                format!(
                    "format = {format} AND seg IN \
                     (SELECT {segment} FROM {table} WHERE {table} MATCH ?)"
                ),
                words_expression,
            )
        })
        .collect();
    if let (true, Some(expression)) = (features.full_trigrams, substring_expression) {
        lookups.push((
            "seg IN (SELECT rowid FROM history_subs WHERE history_subs MATCH ?)".to_string(),
            expression,
        ));
    }
    let placeholders = vec!["?"; sources.len()].join(", ");
    for (rule, expression) in lookups {
        let sql = format!(
            "SELECT session_id FROM history_segments WHERE source IN ({placeholders}) AND {rule}"
        );
        let mut query = sqlx::query(&sql);
        for source in sources {
            query = query.bind(source.as_str());
        }
        for row in query.bind(expression).fetch_all(&mut *tx).await? {
            let key: String = row.try_get("session_id")?;
            if let Some(id) = key.strip_prefix(CONVERSATION_KEY_PREFIX) {
                out.insert(id.to_string());
            }
        }
    }
    Ok(out)
}

/// The features the segment tables of the store `conn` is on record
/// (`history_meta`), for a write that has no store at hand (the sync
/// machine's merge, an adapter page). The default when none is recorded.
pub(crate) async fn stored_features(
    conn: &mut AnyConnection,
) -> ChatHistoryResult<HistoryIndexFeatures> {
    Ok(meta_get(conn, META_SEGMENT_INDEX)
        .await?
        .as_deref()
        .and_then(parse_meta)
        .map(|(_, features)| features)
        .unwrap_or_default())
}

/// Remove every segment of the record `session_id` as it is stored now (its
/// payload renders their values), before a write replaces its payload.
/// Nothing when it has none.
pub(crate) async fn drop_record_segments(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    session_id: &str,
) -> ChatHistoryResult<()> {
    if segment_rows(conn, session_id).await?.is_empty() {
        return Ok(());
    }
    let row = sqlx::query("SELECT payload_frame FROM chat_sessions WHERE session_id = ?")
        .bind(session_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let frame: Vec<u8> = row.try_get("payload_frame")?;
    let payload: crate::chat_history::ChatConversationPayload =
        serde_json::from_slice(&crate::chat_history::decompress_framed(&frame)?)?;
    delete_segments(
        conn,
        features,
        session_id,
        &payload.title,
        &payload.turns,
        &crate::chat_history::session_index::payload_turn_kinds(&payload),
        |_| true,
        usize::MAX,
    )
    .await?;
    Ok(())
}

/// Index every segment of the record `session_id` as it is stored now (after
/// a write of its payload), under its own tenant and its kind's source.
pub(crate) async fn index_record(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    session_id: &str,
    payload: &crate::chat_history::ChatConversationPayload,
) -> ChatHistoryResult<()> {
    let row = sqlx::query("SELECT org_id, session_kind FROM chat_sessions WHERE session_id = ?")
        .bind(session_id)
        .fetch_one(&mut *conn)
        .await?;
    let org_id: String = row.try_get("org_id")?;
    let kind: Option<String> = row.try_get("session_kind")?;
    insert_segments(
        conn,
        features,
        &org_id,
        session_id,
        record_source(kind.as_deref()),
        &payload.title,
        &payload.turns,
        &crate::chat_history::session_index::payload_turn_kinds(payload),
        &super::segments::all_ranges(&payload.turns),
    )
    .await?;
    Ok(())
}

impl super::Fts5HistoryStore {
    /// The records (chat and coding sessions) a chat-history search finds
    /// candidates among, by
    /// the rule of the token rows the segments replace (every 3-gram of
    /// every query word, or with no 3-gram every word): with
    /// `full-trigrams`, the records holding each of `trigrams`
    /// ([`trigram_sessions`]), else, and when `trigrams` is empty, those
    /// whose word table holds each of `words` ([`word_sessions`]).
    pub(crate) async fn record_candidates(
        &self,
        words: &[String],
        trigrams: &[String],
    ) -> ChatHistoryResult<BTreeSet<String>> {
        let features = self.index_features();
        let mut pooled = self.pool.acquire().await?;
        // One snapshot for every read (see [`conversation_candidates`]).
        let mut conn = sqlx::Connection::begin(&mut *pooled).await?;
        let previous = super::fts_segment_upgrade::upgrade_open(&mut conn).await?;
        let mut intersection: Option<BTreeSet<String>> = None;
        let narrow = |intersection: &mut Option<BTreeSet<String>>, set: BTreeSet<String>| {
            *intersection = Some(match intersection.take() {
                None => set,
                Some(previous) => previous.intersection(&set).cloned().collect(),
            });
        };
        if features.full_trigrams && !trigrams.is_empty() {
            for trigram in trigrams {
                let set = trigram_sessions(&mut conn, features, trigram).await?.unwrap_or_default();
                narrow(&mut intersection, set);
                if intersection.as_ref().is_some_and(BTreeSet::is_empty) {
                    break;
                }
            }
        } else {
            for word in words {
                let set = word_sessions(&mut conn, word, previous).await?;
                narrow(&mut intersection, set);
                if intersection.as_ref().is_some_and(BTreeSet::is_empty) {
                    break;
                }
            }
        }
        // SDS30 (SDS-AREQ13): the candidates are the segment index's, with
        // no second check against the blind index's tokens (its stop words
        // and per-session caps), so every indexed word is searchable and no
        // payload is decompressed to choose candidates.
        Ok(intersection.unwrap_or_default())
    }

    /// The records a chat-history search finds, each with its score, read
    /// from the segment index alone (`specs/Encrypted-Chat-History-Database.md`
    /// § "One ranking for chat-history and coding-session search").
    ///
    /// Every word of `words` must be found in a record: as a word of the
    /// stemmed word table, else (with `full-trigrams`, a word of three or more
    /// characters) as a contiguous substring of the trigram table. A record
    /// missing one is not found. With no word (`words` empty: stop words or
    /// one-letter words only), `whole_query` must be such a substring.
    ///
    /// A record's score is the sum over the words of [`word_scores`]: its
    /// best class-weighted `bm25()` over its segments.
    pub(crate) async fn index_scores(
        &self,
        words: &[String],
        whole_query: &str,
    ) -> ChatHistoryResult<BTreeMap<String, f64>> {
        let features = self.index_features();
        let mut pooled = self.pool.acquire().await?;
        // One snapshot for every read (see [`conversation_candidates`]).
        let mut conn = sqlx::Connection::begin(&mut *pooled).await?;
        let previous = super::fts_segment_upgrade::upgrade_open(&mut conn).await?;
        let scope = CHAT_SEARCH_SCOPE;
        if words.is_empty() {
            return substring_scores(
                &mut conn,
                features,
                scope,
                &whole_query.trim().to_lowercase(),
            )
            .await;
        }
        let mut total: Option<BTreeMap<String, f64>> = None;
        for word in words {
            let scores = word_scores(&mut conn, features, previous, scope, word).await?;
            total = Some(crate::chat_history::add_word_scores(total.take(), scores));
            if total.as_ref().is_some_and(BTreeMap::is_empty) {
                break;
            }
        }
        Ok(total.unwrap_or_default())
    }
}
