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

use std::collections::BTreeSet;

use sqlx::{AnyConnection, Row as _};

use super::query::fts_string;
use super::segments::{
    HistoryIndexFeatures, MAX_VOCABULARY_EXPANSION, SegmentRange, SegmentText, TextClass,
    WORD_ROW_SEGMENT, WordProbe, render_segment, render_segment_words, suggestions_for, trigrams,
    vocabulary_words, word_rowid,
};
use crate::chat_history::session_index::IndexedTurnKind;
use crate::chat_history::{ChatHistoryError, ChatHistoryResult, ChatTurn};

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
    // format is rebuilt first, so it is never split across the two. A record
    // too large to rebuild in one transaction (0.6.18 HF-history-wal,
    // `UPGRADE_RECORD_MAX_FRAME_BYTES`) is not: its new segments are written
    // in the previous format too, so it stays in one format, in that one.
    let mut keep_previous = false;
    if super::fts_segment_upgrade::is_previous(conn, session_id).await? {
        if super::fts_segment_upgrade::deferred_for_size(conn, session_id).await? {
            keep_previous = true;
        } else {
            super::fts_segment_upgrade::upgrade_record(
                conn, features, session_id, title, turns, kinds,
            )
            .await?;
        }
    }
    let format = if keep_previous {
        super::fts_segment_upgrade::PREVIOUS_FORMAT
    } else {
        super::segments::SEGMENT_FORMAT
    };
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
        .bind(i64::from(format))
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
        if keep_previous {
            // The full-trigram row (the same in both formats) and the
            // previous format's one word row of the segment's whole text.
            index_text(conn, features, seg, &text, &[]).await?;
            super::fts_segment_upgrade::insert_previous_word_row(conn, seg, &text).await?;
        } else {
            let words = render_segment_words(title, turns, kinds, *range, features);
            index_text(conn, features, seg, &text, &words).await?;
        }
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
        // Whether the caller removes EVERY segment, over however many calls
        // its `limit` takes (0.6.18 HF-history-wal): a batched replace
        // (`replace_entry_in_batches`) removes them all a batch at a time, and
        // removing format-2 segments never splits a record; nothing new is
        // written until none is left. With `limit >= rows.len()` here, its
        // first batch of any multi-batch format-2 record rebuilt the WHOLE
        // record first, in that batch's one transaction.
        let all = rows.iter().all(|(_, range)| remove(*range));
        // A record too large to rebuild in one transaction (0.6.18
        // HF-history-wal) stays in the previous format: its removed segments
        // go as a whole record's do, their previous word rows left behind.
        if !all && !super::fts_segment_upgrade::deferred_for_size(conn, session_id).await? {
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

/// Did-you-mean suggestions for `word` from the vocabulary of `org_id`: the
/// terms sharing a trigram with it, ranked by similarity.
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
    Ok(suggestions_for(word, terms))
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

impl SegmentIndexReport {
    /// The totals of `self` and `other`.
    fn plus(&self, other: &Self) -> Self {
        Self {
            rebuilt: self.rebuilt || other.rebuilt,
            records: self.records + other.records,
            segments: self.segments + other.segments,
            deferred: self.deferred + other.deferred,
            deferred_bytes: self.deferred_bytes + other.deferred_bytes,
            bytes: self.bytes + other.bytes,
            work_ms: self.work_ms + other.work_ms,
            resuming: self.resuming || other.resuming,
            upgrading: self.upgrading || other.upgrading,
        }
    }
}

/// The backoff between the retries of a background reindex
/// ([`super::Fts5HistoryStore::finish_reindex_retrying`]): `first`, doubling,
/// at most `max`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReindexRetry {
    /// The first retry's delay.
    pub first: std::time::Duration,
    /// The longest delay.
    pub max: std::time::Duration,
}

/// 5 s, doubling, at most 5 min.
pub const DEFAULT_REINDEX_RETRY: ReindexRetry = ReindexRetry {
    first: std::time::Duration::from_secs(5),
    max: std::time::Duration::from_secs(300),
};

impl ReindexRetry {
    /// The delay before retry number `attempt` (1-based).
    #[must_use]
    pub fn delay(&self, attempt: u32) -> std::time::Duration {
        let doublings = attempt.saturating_sub(1).min(20);
        self.first.saturating_mul(1u32 << doublings).min(self.max)
    }
}

/// Whether `error` is one a later attempt can get past: a pool acquire
/// timeout, or SQLite busy or locked (primary codes 5 and 6, extended codes
/// included).
#[must_use]
pub fn is_transient_reindex_error(error: &ChatHistoryError) -> bool {
    match error {
        ChatHistoryError::Database(sqlx::Error::PoolTimedOut) => true,
        ChatHistoryError::Database(sqlx::Error::Database(db)) => db
            .code()
            .and_then(|code| code.parse::<i32>().ok())
            .is_some_and(|code| matches!(code & 0xff, 5 | 6)),
        _ => false,
    }
}

/// Tests only: injected failures of the reindex's next batches.
static INJECTED_REINDEX_FAILURES: std::sync::Mutex<Vec<bool>> = std::sync::Mutex::new(Vec::new());

/// Tests only: make the reindex's next batches fail, in order: `true` with a
/// pool timeout (transient), `false` with an error that is not.
#[doc(hidden)]
pub fn fail_next_reindex_batches_for_tests(transient: &[bool]) {
    let mut queue = INJECTED_REINDEX_FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    queue.extend_from_slice(transient);
}

fn take_injected_reindex_failure() -> Option<ChatHistoryError> {
    let mut queue = INJECTED_REINDEX_FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if queue.is_empty() {
        return None;
    }
    Some(if queue.remove(0) {
        ChatHistoryError::Database(sqlx::Error::PoolTimedOut)
    } else {
        ChatHistoryError::InvalidArgument("an injected reindex failure".to_string())
    })
}

/// Tests only: begin a write transaction on `pool` and roll it back
/// (0.6.18 HF-tx-leak: a cancelled begin must leave no pooled connection
/// inside a transaction).
///
/// # Errors
///
/// As the transaction's begin.
#[doc(hidden)]
pub async fn begin_write_transaction_for_tests(pool: &sqlx::AnyPool) -> ChatHistoryResult<()> {
    let tx = crate::chat_history::ImmediateTx::begin(pool).await?;
    tx.rollback().await;
    Ok(())
}

/// How the background reindex and the segment upgrade pace themselves
/// between their bounded transactions (0.6.18 HF-pacing). Each batch is
/// followed by a pause of the LONGEST of: the writer yield
/// ([`super::fts_session_index::SQLITE_WRITER_YIELD`]); `duty` times the
/// batch's own time (duty 3 keeps the work at most a quarter of a core); and
/// what `records_per_sec` leaves of the batch's share of a second.
///
/// On production (2026-12-03) the hub sat at its 3-core quota, throttled in
/// 77% of its periods, before the 10,291-record reindex began: the reindex's
/// only pacing was the fixed 100 ms yield, so a backlog kept about a core
/// busy. A server sets this once at start, from its environment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReindexPacing {
    /// The pause after a batch, as a multiple of the batch's own time.
    pub duty: u32,
    /// The most records a second, over a batch and its pause; `None`: no
    /// rate limit.
    pub records_per_sec: Option<f64>,
    /// When batches may start (UTC); `None`: at any time
    /// (0.6.18 HF-reindex-window).
    pub window: Option<ReindexWindow>,
}

/// The default pacing: duty 3, no rate limit, no window.
pub const DEFAULT_REINDEX_PACING: ReindexPacing = ReindexPacing {
    duty: 3,
    records_per_sec: None,
    window: None,
};

/// The daily window (UTC) in which the background reindex and the segment
/// upgrade start batches, so a backlog runs while the fleet is idle
/// (0.6.18 HF-reindex-window): from `start` to `end`, minutes after
/// midnight; a window whose end is before its start wraps midnight. A batch
/// in progress at its end finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReindexWindow {
    /// Its first minute (0..1440).
    pub start: u16,
    /// The minute after its last (0..1440), never `start`.
    pub end: u16,
}

/// Minutes in a day.
const DAY_MINUTES: u16 = 24 * 60;

impl ReindexWindow {
    /// Parse `HH:MM-HH:MM`.
    ///
    /// # Errors
    ///
    /// A message when it is not two distinct times of day.
    pub fn parse(value: &str) -> Result<Self, String> {
        fn minute(time: &str) -> Option<u16> {
            let (hours, minutes) = time.trim().split_once(':')?;
            let hours: u16 = hours.parse().ok()?;
            let minutes: u16 = minutes.parse().ok()?;
            (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
        }
        let (start, end) = value
            .split_once('-')
            .ok_or_else(|| format!("window '{value}' is not HH:MM-HH:MM"))?;
        let (Some(start), Some(end)) = (minute(start), minute(end)) else {
            return Err(format!("window '{value}' is not HH:MM-HH:MM (UTC)"));
        };
        if start == end {
            return Err(format!("window '{value}' is empty"));
        }
        Ok(Self { start, end })
    }

    /// How long from `minute_of_day` (and `second` into it) until the window
    /// opens; zero inside it.
    #[must_use]
    pub fn wait_from(&self, minute_of_day: u16, second: u8) -> std::time::Duration {
        let inside = if self.start < self.end {
            (self.start..self.end).contains(&minute_of_day)
        } else {
            minute_of_day >= self.start || minute_of_day < self.end
        };
        if inside {
            return std::time::Duration::ZERO;
        }
        let minutes = (self.start + DAY_MINUTES - minute_of_day) % DAY_MINUTES;
        std::time::Duration::from_secs(u64::from(minutes) * 60).saturating_sub(
            std::time::Duration::from_secs(u64::from(second)),
        )
    }

    /// How long from now until the window opens; zero inside it.
    #[must_use]
    pub fn wait_now(&self) -> std::time::Duration {
        use chrono::Timelike as _;
        let now = chrono::Utc::now();
        let minute = u16::try_from(now.hour() * 60 + now.minute()).unwrap_or(0);
        self.wait_from(minute, u8::try_from(now.second()).unwrap_or(0))
    }

    /// `HH:MM-HH:MM`.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "{:02}:{:02}-{:02}:{:02}",
            self.start / 60,
            self.start % 60,
            self.end / 60,
            self.end % 60
        )
    }
}

/// How often a wait for the window reads the pacing again (a test changes
/// it; a server sets it once).
const WINDOW_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// Wait until the pacing in force lets a batch start
/// ([`ReindexPacing::window`]).
pub(crate) async fn wait_for_reindex_window() {
    loop {
        let wait = reindex_pacing().window.map_or(std::time::Duration::ZERO, |w| w.wait_now());
        if wait.is_zero() {
            return;
        }
        tokio::time::sleep(wait.min(WINDOW_RECHECK)).await;
    }
}

impl Default for ReindexPacing {
    fn default() -> Self {
        DEFAULT_REINDEX_PACING
    }
}

impl ReindexPacing {
    /// The pause after a batch of `records` that took `elapsed`.
    #[must_use]
    pub fn pause_after(&self, elapsed: std::time::Duration, records: u64) -> std::time::Duration {
        let duty = elapsed.saturating_mul(self.duty);
        let rate = self
            .records_per_sec
            .filter(|rate| rate.is_finite() && *rate > 0.0)
            .map(|rate| {
                std::time::Duration::from_secs_f64(records as f64 / rate).saturating_sub(elapsed)
            })
            .unwrap_or_default();
        super::fts_session_index::SQLITE_WRITER_YIELD.max(duty).max(rate)
    }
}

static REINDEX_PACING: std::sync::RwLock<ReindexPacing> =
    std::sync::RwLock::new(DEFAULT_REINDEX_PACING);

/// Set the pacing of the background reindex and segment upgrade
/// (process-wide; a server sets it once at start).
pub fn set_reindex_pacing(pacing: ReindexPacing) {
    *REINDEX_PACING.write().unwrap_or_else(std::sync::PoisonError::into_inner) = pacing;
}

/// The pacing in force ([`set_reindex_pacing`]).
#[must_use]
pub fn reindex_pacing() -> ReindexPacing {
    *REINDEX_PACING.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reindex_retry_doubles_to_its_cap_and_retries_only_transient_errors() {
        use std::time::Duration;
        let retry = DEFAULT_REINDEX_RETRY;
        assert_eq!(retry.delay(1), Duration::from_secs(5));
        assert_eq!(retry.delay(2), Duration::from_secs(10));
        assert_eq!(retry.delay(7), Duration::from_secs(300));
        assert_eq!(retry.delay(1000), Duration::from_secs(300));
        assert!(is_transient_reindex_error(&ChatHistoryError::Database(
            sqlx::Error::PoolTimedOut
        )));
        assert!(!is_transient_reindex_error(
            &ChatHistoryError::InvalidArgument("x".into())
        ));
        assert!(!is_transient_reindex_error(&ChatHistoryError::Database(
            sqlx::Error::RowNotFound
        )));
    }

    /// 0.6.18 HF-reindex-window: a window parses from `HH:MM-HH:MM` (UTC),
    /// may wrap midnight, and says how long until it opens.
    #[test]
    fn a_reindex_window_parses_wraps_midnight_and_waits_until_it_opens() {
        use std::time::Duration;
        let night = ReindexWindow::parse("22:00-06:30").expect("a window");
        assert_eq!(night, ReindexWindow { start: 22 * 60, end: 6 * 60 + 30 });
        assert_eq!(night.render(), "22:00-06:30");
        // Inside, across midnight.
        for minute in [22 * 60, 23 * 60 + 59, 0, 6 * 60 + 29] {
            assert_eq!(night.wait_from(minute, 0), Duration::ZERO, "{minute}");
        }
        // Outside: until 22:00.
        assert_eq!(night.wait_from(6 * 60 + 30, 0), Duration::from_secs(930 * 60));
        assert_eq!(night.wait_from(21 * 60 + 59, 30), Duration::from_secs(30));
        let day = ReindexWindow::parse("09:00-17:00").expect("a window");
        assert_eq!(day.wait_from(12 * 60, 0), Duration::ZERO);
        assert_eq!(day.wait_from(17 * 60, 0), Duration::from_secs(16 * 3600));
        assert_eq!(day.wait_from(8 * 60, 0), Duration::from_secs(3600));
        for bad in ["", "22:00", "22:00-22:00", "24:00-01:00", "1:60-2:00", "a-b", "22-06"] {
            assert!(ReindexWindow::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_pacing_pauses_three_times_a_batch_and_honours_a_record_rate() {
        use std::time::Duration;
        let pacing = ReindexPacing::default();
        assert_eq!(
            pacing.pause_after(Duration::from_secs(1), 64),
            Duration::from_secs(3),
            "the reindex sleeps 3x its batch's time: at most a quarter of a core"
        );
        // A quick batch still yields the writer.
        assert_eq!(
            pacing.pause_after(Duration::from_millis(1), 64),
            super::super::fts_session_index::SQLITE_WRITER_YIELD
        );
        // 64 records at 20 a second take 3.2 s with their pause.
        let limited = ReindexPacing {
            duty: 0,
            records_per_sec: Some(20.0),
            window: None,
        };
        assert_eq!(
            limited.pause_after(Duration::from_millis(200), 64),
            Duration::from_secs(3)
        );
        // The longer of the two wins.
        let both = ReindexPacing {
            duty: 3,
            records_per_sec: Some(1000.0),
            window: None,
        };
        assert_eq!(
            both.pause_after(Duration::from_secs(1), 64),
            Duration::from_secs(3)
        );
        // A nonsensical rate is no limit.
        let bad = ReindexPacing {
            duty: 0,
            records_per_sec: Some(f64::NAN),
            window: None,
        };
        assert_eq!(
            bad.pause_after(Duration::from_secs(1), 64),
            super::super::fts_session_index::SQLITE_WRITER_YIELD
        );
    }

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

/// A rebuild of the segment tables a store's open left to the background
/// (0.6.18 HF-rebuild-bg): its value is the segment-index meta the rebuilt
/// tables will record. While it is set, the old tables are dropped one per
/// transaction ([`super::Fts5HistoryStore::reindex_step`]), then the new ones
/// are created and the rebuild cursor takes over.
const META_REBUILD_PENDING: &str = "segment-index-rebuild-pending";

/// The tables a rebuild replaces. They are retired by renaming, never
/// dropped (0.6.18 HF-rebuild-retire): dropping a table walks and frees every
/// one of its pages; production's open dropped them all in ONE transaction
/// (~48 GB of FTS pages), which never committed before the hub restarted, and
/// hff7's first single-table DROP held the writer for over an hour.
const REBUILD_DROPPED_TABLES: [&str; 9] = [
    super::fts_segment_upgrade::PREVIOUS_WORDS,
    "history_words",
    "history_subs",
    "history_vocab_subs",
    "history_vocab",
    "history_segments",
    "conversations_words",
    "conversations_subs",
    "chat_session_tokens",
];

/// The `history_meta` key listing the tables rebuilds retired, comma
/// separated (0.6.18 HF-rebuild-retire): dead pages a maintenance window
/// drops (or VACUUMs) with the store stopped.
pub(crate) const META_REBUILD_RETIRED: &str = "segment-index-retired";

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
    /// Records a rebuild left unindexed because they are too large to index
    /// in one transaction (`fts_segment_upgrade::UPGRADE_RECORD_MAX_FRAME_BYTES`,
    /// 0.6.18 HF-reindex). Their cursor moved past them.
    pub deferred: u64,
    /// The stored (compressed) payload bytes of the deferred records.
    pub deferred_bytes: u64,
    /// The decoded payload bytes of the records the rebuild indexed
    /// (0.6.18 HF-reindex-log).
    pub bytes: u64,
    /// Milliseconds the rebuild's batches took, pauses excluded
    /// ([`super::Fts5HistoryStore::finish_reindex_in_turns`]).
    pub work_ms: u64,
    /// Whether an interrupted rebuild is left to the background
    /// ([`super::Fts5HistoryStore::finish_reindex_in_turns`]): an open does
    /// not resume it (0.6.18 HF-reindex).
    pub resuming: bool,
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

/// [`meta_set`] in its own short write transaction on `pool`.
async fn meta_set_now(pool: &sqlx::AnyPool, key: &str, value: &str) -> ChatHistoryResult<()> {
    let mut tx = crate::chat_history::ImmediateTx::begin(pool).await?;
    let result = meta_set(tx.conn(), key, value).await;
    tx.finish(result).await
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
        let (recorded_raw, resuming, upgrading, pending, holds_data) = {
            let mut conn = self.pool.acquire().await?;
            let recorded = meta_get(&mut conn, META_SEGMENT_INDEX).await?;
            let resuming = meta_get(&mut conn, META_REBUILD_CURSOR).await?.is_some();
            let upgrading = super::fts_segment_upgrade::upgrade_open(&mut conn).await?;
            let pending = meta_get(&mut conn, META_REBUILD_PENDING).await?;
            let holds_data = store_holds_data(&mut conn).await?;
            (recorded, resuming, upgrading, pending, holds_data)
        };
        let recorded = recorded_raw.as_deref().and_then(parse_meta);
        // A rebuild an earlier open left to the background is still running:
        // the store serves as it is (0.6.18 HF-rebuild-bg).
        if wanted.is_none() {
            if let Some(target) = pending.as_deref().and_then(parse_meta) {
                self.set_index_features(target.1);
                return Ok(SegmentIndexReport {
                    resuming: true,
                    upgrading,
                    ..SegmentIndexReport::default()
                });
            }
        }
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
            // A rebuild to the recorded features was interrupted, and nothing
            // asks for other features (a store's open): the store serves now
            // and the server finishes the rebuild in the background, a bounded
            // transaction at a time (0.6.18 HF-reindex,
            // [`super::Fts5HistoryStore::finish_reindex_in_turns`]). Production's
            // open resumed it inline: its batch read 64 whole records, a giant
            // among them, in one transaction that never committed before the
            // hub restarted, so no open since 2026-12-01 returned.
            (Some(features), true) if wanted.is_none() => {
                let mut conn = self.pool.acquire().await?;
                super::fts_segment_upgrade::ensure_format_column(
                    &mut conn,
                    super::segments::SEGMENT_FORMAT,
                )
                .await?;
                self.set_index_features(features);
                Ok(SegmentIndexReport {
                    resuming: true,
                    upgrading,
                    ..SegmentIndexReport::default()
                })
            }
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
            // Another format, unreadable features or NO recorded segment
            // index, on a store that holds data, and nothing asks for
            // features (a store's open): the rebuild is left to the
            // background, its drops one table per transaction (0.6.18
            // HF-rebuild-bg). Production's open ran it inline, its drops in
            // one transaction that never committed. Its store recorded no
            // segment index at all (the 2026-12-01 rebuild never reached the
            // end, where the meta is written), so hff6, which asked for a
            // recorded one, still rebuilt inline (0.6.18 HF-rebuild-nometa).
            (current, _) if wanted.is_none() && (recorded_raw.is_some() || holds_data) => {
                let features = current.unwrap_or_default();
                meta_set_now(&self.pool, META_REBUILD_PENDING, &meta_value(features)).await?;
                self.set_index_features(features);
                Ok(SegmentIndexReport {
                    resuming: true,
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

    /// Retire the segment tables, create them for `features` and index every
    /// coding record again ([`Self::reindex_records`]).
    async fn rebuild_segment_tables(
        &self,
        features: HistoryIndexFeatures,
    ) -> ChatHistoryResult<SegmentIndexReport> {
        meta_set_now(&self.pool, META_REBUILD_PENDING, &meta_value(features)).await?;
        while self.rebuild_drop_step().await? {}
        let mut report = Box::pin(self.reindex_records(features)).await?;
        report.rebuilt = true;
        Ok(report)
    }

    /// The table phase of a pending rebuild, in ONE short transaction
    /// (0.6.18 HF-rebuild-retire): every old table that still exists is
    /// RENAMED out of the way (`<name>_retired`, recorded in
    /// [`META_REBUILD_RETIRED`]), the tables for the pending features are
    /// created and the rebuild cursor takes over. A rename rewrites the schema
    /// rows only (FTS5 renames its shadow tables), so the step holds the
    /// writer for milliseconds and never reads the old tables' pages. The
    /// retired tables stay, dead, until a maintenance window drops them or
    /// VACUUMs the file. Returns whether a step ran (`false`: no rebuild is
    /// pending).
    ///
    /// hff6/hff7 DROPPED the old tables, one per transaction: a DROP reads
    /// every page of the table to free it, and production's first one
    /// (`history_words_v2`, most of a 52 GB file) held the writer for over an
    /// hour, failing every live append meanwhile. A DROP interrupted by a
    /// restart rolls back, so its table is still there for this step.
    async fn rebuild_drop_step(&self) -> ChatHistoryResult<bool> {
        let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
        let step = Box::pin(async {
            let Some(target) = meta_get(tx.conn(), META_REBUILD_PENDING).await? else {
                return Ok(None);
            };
            let mut retired: Vec<String> = meta_get(tx.conn(), META_REBUILD_RETIRED)
                .await?
                .map(|list| {
                    list.split(',').filter(|name| !name.is_empty()).map(str::to_string).collect()
                })
                .unwrap_or_default();
            let mut renamed = 0u64;
            for table in REBUILD_DROPPED_TABLES {
                if !schema_has(tx.conn(), table).await? {
                    continue;
                }
                let name = retired_name(tx.conn(), table).await?;
                // The injected failure comes after a first rename, so the
                // step it fails has renamed a table already.
                let statement = if renamed > 0
                    && FAIL_NEXT_DROP.swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    "ALTER TABLE rebuild_retire_injected_failure RENAME TO never".to_string()
                } else {
                    format!("ALTER TABLE {table} RENAME TO {name}")
                };
                sqlx::query(&statement).execute(&mut *tx.conn()).await?;
                retired.push(name);
                renamed += 1;
            }
            meta_set(tx.conn(), META_REBUILD_RETIRED, &retired.join(",")).await?;
            // The previous format's upgrade is over with its tables retired;
            // its index went with `history_segments` (never dropped here: a
            // DROP INDEX reads every page of the index).
            sqlx::query("DELETE FROM history_meta WHERE key = ?")
                .bind(super::fts_segment_upgrade::META_UPGRADE)
                .execute(&mut *tx.conn())
                .await?;
            let features = parse_meta(&target).map(|(_, features)| features).unwrap_or_default();
            // A retired `history_segments` keeps its index's name, so the new
            // table's index takes a free one: `CREATE ... IF NOT EXISTS`
            // under a taken name would create none.
            let segments_index = segments_index_for_new_table(tx.conn()).await?;
            for statement in schema_for(features) {
                if statement == SEGMENTS_INDEX {
                    sqlx::query(&segments_index).execute(&mut *tx.conn()).await?;
                } else {
                    sqlx::query(statement).execute(&mut *tx.conn()).await?;
                }
            }
            reset_vocabulary_mirror(tx.conn()).await?;
            meta_set(tx.conn(), META_SEGMENT_INDEX, &meta_value(features)).await?;
            meta_set(tx.conn(), META_REBUILD_CURSOR, NEWEST_FIRST_CURSOR).await?;
            sqlx::query("DELETE FROM history_meta WHERE key = ?")
                .bind(META_REBUILD_PENDING)
                .execute(&mut *tx.conn())
                .await?;
            Ok(Some((features, renamed)))
        })
        .await;
        let ran = match step {
            Ok(Some((features, renamed))) => {
                tx.finish(Ok(())).await?;
                self.set_index_features(features);
                REBUILD_DROPS.fetch_add(renamed, std::sync::atomic::Ordering::Relaxed);
                true
            }
            Ok(None) => {
                tx.finish(Ok(())).await?;
                false
            }
            Err(error) => return tx.finish(Err(error)).await,
        };
        Ok(ran)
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
        // Writes that run while the rebuild does use the new features.
        self.set_index_features(features);
        self.finish_reindex_in_turns(|| std::future::ready(()), |_| {}).await
    }

    /// Whether a rebuild of the segment tables is left to finish (its cursor
    /// is recorded): an open leaves it to [`Self::finish_reindex_in_turns`]
    /// (0.6.18 HF-reindex).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn reindex_pending(&self) -> ChatHistoryResult<bool> {
        let mut conn = self.pool.acquire().await?;
        Ok(meta_get(&mut conn, META_REBUILD_CURSOR).await?.is_some()
            || meta_get(&mut conn, META_REBUILD_PENDING).await?.is_some())
    }

    /// How many records the rebuild has still to index: those after its
    /// cursor, by the primary key alone (no row is read); 0 when no rebuild
    /// is left or it has reached the adapter conversations.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn reindex_records_left(&self) -> ChatHistoryResult<u64> {
        let mut conn = self.pool.acquire().await?;
        // A rebuild still dropping its old tables indexes every record next.
        let cursor = match meta_get(&mut conn, META_REBUILD_CURSOR).await? {
            Some(cursor) => cursor,
            None if meta_get(&mut conn, META_REBUILD_PENDING).await?.is_some() => String::new(),
            None => return Ok(0),
        };
        let left: i64 = match RecordWalk::of_cursor(&cursor) {
            None => return Ok(0),
            Some(RecordWalk::Ascending(after)) => {
                sqlx::query_scalar("SELECT COUNT(*) FROM chat_sessions WHERE session_id > ?")
                    .bind(after)
                    .fetch_one(&mut *conn)
                    .await?
            }
            Some(RecordWalk::Newest(None)) => {
                sqlx::query_scalar("SELECT COUNT(*) FROM chat_sessions")
                    .fetch_one(&mut *conn)
                    .await?
            }
            Some(RecordWalk::Newest(Some(below))) => {
                sqlx::query_scalar("SELECT COUNT(*) FROM chat_sessions WHERE rowid < ?")
                    .bind(below)
                    .fetch_one(&mut *conn)
                    .await?
            }
        };
        Ok(u64::try_from(left).unwrap_or(0))
    }

    /// Restart a rebuild an older build started (an ascending `r:` cursor)
    /// as a newest-first walk from the newest record (0.6.18
    /// HF-reindex-order, the server's opt-in `restart=newest`): the records
    /// it had passed are indexed again, which is idempotent. The replaced
    /// cursor and how many records it had passed; `None`, changing nothing,
    /// when the walk is newest first already, on the adapter conversations
    /// (`c:`), or no rebuild is left.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn restart_reindex_newest_first(&self) -> ChatHistoryResult<Option<(String, u64)>> {
        let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(async {
            let Some(cursor) = meta_get(tx.conn(), META_REBUILD_CURSOR).await? else {
                return Ok(None);
            };
            let Some(RecordWalk::Ascending(after)) = RecordWalk::of_cursor(&cursor) else {
                return Ok(None);
            };
            let passed: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM chat_sessions WHERE session_id <= ?")
                    .bind(after)
                    .fetch_one(&mut *tx.conn())
                    .await?;
            let restarted = NEWEST_FIRST_CURSOR;
            meta_set(tx.conn(), META_REBUILD_CURSOR, restarted).await?;
            Ok(Some((cursor, u64::try_from(passed).unwrap_or(0))))
        })
        .await;
        tx.finish(result).await
    }

    /// One bounded transaction of the rebuild: the next batch after the
    /// cursor, committed with the cursor past it; `None` once the rebuild is
    /// over (its cursor cleared) or there is none.
    ///
    /// # Errors
    ///
    /// A database error, or a record whose payload does not decode.
    pub async fn reindex_step(&self) -> ChatHistoryResult<Option<SegmentIndexReport>> {
        // A pending rebuild retires its old tables first, in one step.
        if Box::pin(self.rebuild_drop_step()).await? {
            return Ok(Some(SegmentIndexReport {
                rebuilt: true,
                ..SegmentIndexReport::default()
            }));
        }
        // Tests only: a failure where a batch would run (0.6.18 HF-reindex-retry).
        if let Some(error) = take_injected_reindex_failure() {
            return Err(error);
        }
        let features = self.index_features();
        let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(async {
            let Some(cursor) = meta_get(tx.conn(), META_REBUILD_CURSOR).await? else {
                return Ok(None);
            };
            let batch = match cursor.strip_prefix("c:") {
                None => {
                    let walk = RecordWalk::of_cursor(&cursor).unwrap_or(RecordWalk::Newest(None));
                    reindex_record_batch(tx.conn(), features, &walk).await?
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
        tx.finish(result).await
    }

    /// Finish the rebuild ([`Self::reindex_step`] until none is left), each
    /// step run while holding what `turn` resolves to, with SQLite's writer
    /// left free between steps; `progress` gets the running totals after
    /// each. A server passes its one-rebuild-at-a-time turn and runs this in
    /// the background after the store opened (0.6.18 HF-reindex).
    ///
    /// # Errors
    ///
    /// As [`Self::reindex_step`]. What was indexed stays indexed: the next
    /// run goes on from the cursor.
    pub async fn finish_reindex_in_turns<Turn, Held>(
        &self,
        mut turn: impl FnMut() -> Turn,
        mut progress: impl FnMut(&SegmentIndexReport),
    ) -> ChatHistoryResult<SegmentIndexReport>
    where
        Turn: std::future::Future<Output = Held>,
    {
        let mut report = SegmentIndexReport {
            rebuilt: true,
            ..SegmentIndexReport::default()
        };
        loop {
            wait_for_reindex_window().await;
            let held = turn().await;
            let started = std::time::Instant::now();
            let step = Box::pin(self.reindex_step()).await;
            let elapsed = started.elapsed();
            drop(held);
            let Some(batch) = step? else {
                return Ok(report);
            };
            report.records += batch.records;
            report.segments += batch.segments;
            report.deferred += batch.deferred;
            report.deferred_bytes += batch.deferred_bytes;
            report.bytes += batch.bytes;
            report.work_ms += u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            progress(&report);
            if batch.records + batch.deferred > 0 {
                // Paced (0.6.18 HF-pacing): a duty cycle and a record rate.
                let pause = reindex_pacing().pause_after(elapsed, batch.records + batch.deferred);
                tokio::time::sleep(pause).await;
            }
        }
    }

    /// [`Self::finish_reindex_in_turns`], retried after a TRANSIENT failure
    /// ([`is_transient_reindex_error`]: a pool acquire timeout, SQLite busy or
    /// locked) with a capped exponential backoff ([`ReindexRetry`]), until it
    /// finishes or fails otherwise (0.6.18 HF-reindex-retry). `on_retry` gets
    /// each retry's number, its delay and the error before the wait;
    /// `progress` gets totals that carry across the attempts. Each step
    /// commits or rolls back its own transaction, so a retry starts on a
    /// clean connection; what was indexed stays indexed, and the retry goes
    /// on from the cursor.
    ///
    /// On production (2026-12-03) one pool timeout ended the background
    /// reindex for the process's life (done 0 of 10,291 for hours).
    ///
    /// # Errors
    ///
    /// The first error that is not transient.
    pub async fn finish_reindex_retrying<Turn, Held>(
        &self,
        mut turn: impl FnMut() -> Turn,
        mut progress: impl FnMut(&SegmentIndexReport),
        retry: ReindexRetry,
        mut on_retry: impl FnMut(u32, std::time::Duration, &ChatHistoryError),
    ) -> ChatHistoryResult<SegmentIndexReport>
    where
        Turn: std::future::Future<Output = Held>,
    {
        let mut base = SegmentIndexReport {
            rebuilt: true,
            ..SegmentIndexReport::default()
        };
        let mut attempt = 0u32;
        loop {
            let mut last = SegmentIndexReport::default();
            let result = self
                .finish_reindex_in_turns(&mut turn, |report: &SegmentIndexReport| {
                    last = *report;
                    progress(&base.plus(report));
                })
                .await;
            match result {
                Ok(report) => return Ok(base.plus(&report)),
                Err(error) if is_transient_reindex_error(&error) => {
                    base = base.plus(&last);
                    attempt += 1;
                    let delay = retry.delay(attempt);
                    on_retry(attempt, delay, &error);
                    tokio::time::sleep(delay).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// Whether the schema holds a table named `name`.
async fn schema_has(conn: &mut AnyConnection, name: &str) -> ChatHistoryResult<bool> {
    Ok(
        sqlx::query("SELECT 1 AS one FROM sqlite_master WHERE name = ?")
            .bind(name)
            .fetch_optional(&mut *conn)
            .await?
            .is_some(),
    )
}

/// [`SEGMENTS_INDEX`] for the `history_segments` a rebuild creates: under
/// its usual name unless a retired table's index holds it, then under the
/// first free `idx_history_segments_org_rebuilt[_<n>]`.
async fn segments_index_for_new_table(conn: &mut AnyConnection) -> ChatHistoryResult<String> {
    let mut n = 0u32;
    loop {
        let name = match n {
            0 => "idx_history_segments_org".to_string(),
            1 => "idx_history_segments_org_rebuilt".to_string(),
            n => format!("idx_history_segments_org_rebuilt_{n}"),
        };
        let taken = sqlx::query(
            "SELECT 1 AS one FROM sqlite_master WHERE name = ? AND tbl_name <> 'history_segments'",
        )
        .bind(&name)
        .fetch_optional(&mut *conn)
        .await?
        .is_some();
        if !taken {
            return Ok(SEGMENTS_INDEX.replacen("idx_history_segments_org", &name, 1));
        }
        n += 1;
    }
}

/// The name `table` is retired under: `<table>_retired`, or with a number
/// when an earlier rebuild retired one under that name. An FTS5 table's
/// shadow tables take the new name as their prefix, so it must be free too.
async fn retired_name(conn: &mut AnyConnection, table: &str) -> ChatHistoryResult<String> {
    let mut n = 1u32;
    loop {
        let name = if n == 1 {
            format!("{table}_retired")
        } else {
            format!("{table}_retired_{n}")
        };
        let taken = sqlx::query(
            "SELECT 1 AS one FROM sqlite_master WHERE name = ? OR name LIKE ? ESCAPE '\\'",
        )
        .bind(&name)
        .bind(format!("{}\\_%", name.replace('_', "\\_")))
        .fetch_optional(&mut *conn)
        .await?
        .is_some();
        if !taken {
            return Ok(name);
        }
        n += 1;
    }
}

/// Whether the store holds anything a rebuild must index or drop: a record,
/// a conversation, or a table a rebuild drops. A new store holds none of
/// them, and its open creates the segment tables at once. Reads the schema
/// and the first row of two tables only: never a scan. (Before 0.6.18
/// HF-rebuild-nometa the rebuild counted the records with token rows,
/// `COUNT(DISTINCT session_id)` over `chat_session_tokens`, a full scan of
/// the legacy table inside the open, for a report field nothing read.)
async fn store_holds_data(conn: &mut AnyConnection) -> ChatHistoryResult<bool> {
    let tables: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ({})",
        REBUILD_DROPPED_TABLES.map(|table| format!("'{table}'")).join(", ")
    ))
    .fetch_one(&mut *conn)
    .await?;
    if tables > 0 {
        return Ok(true);
    }
    let rows: i64 = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM chat_sessions) OR EXISTS (SELECT 1 FROM conversations)",
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(rows != 0)
}

/// The cursor a rebuild starts its records with: newest first
/// ([`RecordWalk::Newest`]).
const NEWEST_FIRST_CURSOR: &str = "n:";

/// The order a rebuild walks the records in, from its cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordWalk {
    /// `r:<session_id>` (or a bare id, or empty), written by builds before
    /// 0.6.18 HF-reindex-order: ascending session id, after this one. Kept
    /// so a rebuild in progress resumes in its own order.
    Ascending(String),
    /// `n:<rowid>`: newest first, by creation order (descending `rowid`,
    /// which no update changes, unlike `updated_at`), below this rowid;
    /// `n:` from the newest (0.6.18 HF-reindex-order). A `VACUUM` may
    /// renumber the rowids of `chat_sessions` (no INTEGER PRIMARY KEY), so a
    /// maintenance window that vacuums restarts the walk at `n:`.
    Newest(Option<i64>),
}

impl RecordWalk {
    /// The walk a record cursor continues; `None` for the adapter
    /// conversations' cursor (`c:`).
    fn of_cursor(cursor: &str) -> Option<Self> {
        if cursor.starts_with("c:") {
            return None;
        }
        if let Some(below) = cursor.strip_prefix("n:") {
            return Some(Self::Newest(below.parse().ok()));
        }
        Some(Self::Ascending(cursor.strip_prefix("r:").unwrap_or(cursor).to_string()))
    }
}

/// One rebuild batch of records after the cursor's place in `walk`: the next
/// cursor and what it did; `Some` with the conversations' first cursor once
/// the records are done.
async fn reindex_record_batch(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    walk: &RecordWalk,
) -> ChatHistoryResult<Option<(String, SegmentIndexReport)>> {
    // Ids and stored sizes only (0.6.18 HF-reindex): SQLite takes a blob's
    // length from the record header, so no payload is read here. Production's
    // batch selected `org_id` and `payload_frame` of 64 records at once, and
    // `org_id` is `chat_sessions`' LAST column, after the inline
    // `summary_frame`, `payload_frame` and `source_frame`: any per-row read of
    // a column that follows an inline blob reads the row's whole overflow
    // chain. With a giant among the 64 that one query read gigabytes, in the
    // rebuild's write transaction, before anything was written.
    //
    // A deferred record is left UNINDEXED (not searchable) until records can
    // be indexed in bounded slices (the open question of
    // `issues/2026-12-02-the-segment-index-rebuild-defers-records-too-large-for-one-transaction.org`).
    // Nothing marks it: it is found again by the same size predicate, which
    // covers a record an append has indexed in part since,
    //     SELECT session_id FROM chat_sessions
    //     WHERE length(payload_frame) > <record_frame_limit()>;
    // and, among those, the ones with no segment at all by
    //     ... AND NOT EXISTS (SELECT 1 FROM history_segments g
    //                         WHERE g.session_id = chat_sessions.session_id).
    // Indexing a record again is idempotent (`insert_segments` keeps the
    // ranges it has), so the slices pass may take the whole first set. The
    // format upgrade defers by the same rule (`deferred_for_size`), whose
    // records stay searchable in the previous format instead.
    const COLUMNS: &str = "rowid AS rid, session_id, session_kind, length(payload_frame) AS frame_bytes";
    let rows = match walk {
        RecordWalk::Ascending(after) => {
            sqlx::query(&format!(
                "SELECT {COLUMNS} FROM chat_sessions WHERE session_id > ? ORDER BY session_id LIMIT ?"
            ))
            .bind(after.clone())
            .bind(REBUILD_BATCH_RECORDS)
            .fetch_all(&mut *conn)
            .await?
        }
        RecordWalk::Newest(below) => {
            sqlx::query(&format!(
                "SELECT {COLUMNS} FROM chat_sessions WHERE rowid < ? ORDER BY rowid DESC LIMIT ?"
            ))
            .bind(below.unwrap_or(i64::MAX))
            .bind(REBUILD_BATCH_RECORDS)
            .fetch_all(&mut *conn)
            .await?
        }
    };
    if rows.is_empty() {
        return Ok(Some(("c:0".to_string(), SegmentIndexReport::default())));
    }
    let limit = super::fts_segment_upgrade::record_frame_limit();
    let mut bytes = 0usize;
    let mut last = match walk {
        RecordWalk::Ascending(after) => format!("r:{after}"),
        RecordWalk::Newest(below) => format!("n:{}", below.map(|b| b.to_string()).unwrap_or_default()),
    };
    let mut batch = SegmentIndexReport::default();
    for row in &rows {
        let session_id: String = row.try_get("session_id")?;
        let frame_bytes: Option<i64> = row.try_get("frame_bytes")?;
        let rid: i64 = row.try_get("rid")?;
        last = match walk {
            RecordWalk::Ascending(_) => format!("r:{session_id}"),
            RecordWalk::Newest(_) => format!("n:{rid}"),
        };
        // Too large to index in one transaction: left unindexed, and the
        // cursor moves past it, so a stopped rebuild resumes beyond it.
        if let Some(size) = frame_bytes.filter(|size| *size > limit) {
            let kind: Option<String> = row.try_get("session_kind")?;
            batch.deferred += 1;
            batch.deferred_bytes += u64::try_from(size).unwrap_or(0);
            // On the hub-perf target: the one a production hub's journal keeps.
            tracing::warn!(
                target: crate::PERF_TARGET,
                event = "history_record_deferred",
                phase = "reindex",
                session_id = %session_id,
                session_kind = kind.as_deref().unwrap_or(""),
                frame_bytes = size,
                limit_bytes = limit,
                "history.sqlite: a record too large for one transaction is left unindexed"
            );
            continue;
        }
        let record = sqlx::query(
            "SELECT org_id, session_kind, payload_frame FROM chat_sessions WHERE session_id = ?",
        )
        .bind(&session_id)
        .fetch_one(&mut *conn)
        .await?;
        let org_id: String = record.try_get("org_id")?;
        let kind: Option<String> = record.try_get("session_kind")?;
        let frame: Vec<u8> = record.try_get("payload_frame")?;
        REINDEX_DECODES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let json = crate::chat_history::decompress_framed(&frame)?;
        drop(frame);
        let json_len = json.len();
        bytes += json_len;
        let payload: crate::chat_history::ChatConversationPayload = serde_json::from_slice(&json)?;
        drop(json);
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
        batch.bytes += json_len as u64;
        if bytes >= REBUILD_BATCH_BYTES {
            break;
        }
    }
    Ok(Some((last, batch)))
}

/// Records the rebuild decoded in this process (tests: a deferred record
/// must never be decoded).
static REINDEX_DECODES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tables a rebuild retired in this process (tests: an open retires none).
static REBUILD_DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tests only: the next rebuild rename fails (process-wide, once).
static FAIL_NEXT_DROP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tests only: make the next rebuild step fail at its SECOND table rename
/// (after the first succeeded), as an error inside the step would.
#[doc(hidden)]
pub fn fail_next_rebuild_drop_for_tests() {
    FAIL_NEXT_DROP.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Tests only: how many tables a rebuild retired (process-wide).
#[doc(hidden)]
pub fn rebuild_drops_for_tests() -> u64 {
    REBUILD_DROPS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Tests only: how many records the rebuild decoded (process-wide).
#[doc(hidden)]
pub fn reindex_decodes_for_tests() -> u64 {
    REINDEX_DECODES.load(std::sync::atomic::Ordering::Relaxed)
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
        let found = intersection.unwrap_or_default();
        // The segments index the text as written, stop words and all, while
        // the token rule counts only the words the blind index keeps (no
        // stop words, the caps): each candidate is checked against the
        // tokens its payload yields, so the candidate set is the rule's,
        // token for token, and the chat-history ranking over it is the SDS8
        // store's.
        let mut kept = BTreeSet::new();
        for session_id in found {
            let row = sqlx::query("SELECT payload_frame FROM chat_sessions WHERE session_id = ?")
                .bind(&session_id)
                .fetch_optional(&mut *conn)
                .await?;
            let Some(row) = row else {
                continue;
            };
            let frame: Vec<u8> = row.try_get("payload_frame")?;
            let payload: crate::chat_history::ChatConversationPayload =
                serde_json::from_slice(&crate::chat_history::decompress_framed(&frame)?)?;
            if meets_token_rule(&payload, words, trigrams) {
                kept.insert(session_id);
            }
        }
        Ok(kept)
    }
}

/// Whether the blind-index tokens of `payload`
/// (`chat_history::for_each_session_token`) hold every one of `words`, or
/// every one of `trigrams` (the token rule of a chat-history search).
fn meets_token_rule(
    payload: &crate::chat_history::ChatConversationPayload,
    words: &[String],
    trigrams: &[String],
) -> bool {
    use crate::chat_history::BlindTokenKind;
    let mut held_words: BTreeSet<String> = BTreeSet::new();
    let mut held_trigrams: BTreeSet<String> = BTreeSet::new();
    crate::chat_history::for_each_session_token(
        &payload.title,
        payload.turns.iter().map(|turn| turn.content.as_str()),
        |kind, token| match kind {
            BlindTokenKind::Word => {
                held_words.insert(token.to_string());
            }
            BlindTokenKind::Trigram => {
                held_trigrams.insert(token.to_string());
            }
            _ => {}
        },
    );
    (!words.is_empty() && words.iter().all(|word| held_words.contains(word)))
        || (!trigrams.is_empty() && trigrams.iter().all(|gram| held_trigrams.contains(gram)))
}
