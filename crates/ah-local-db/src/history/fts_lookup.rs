// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The bounded candidate lookup of the coding-session index on SQLite
//! (`specs/Encrypted-Chat-History-Database.md`, "The latency target").
//!
//! A search ranks at most [`SESSION_SEARCH_MAX_CANDIDATES`] candidates, the
//! most recently updated first. The lookup this module replaces found every
//! candidate first: for each query word it joined every matching FTS5 row to
//! `history_segments` for its record and returned the record ids, then read
//! the `chat_sessions` row of every candidate, and only then kept the most
//! recent 2,000. Each step grew with the store, per matching row or per
//! candidate, in SQL and in Rust. The class lookups that rank the capped
//! candidates did the same join again.
//!
//! Here the index is read once per word, and only as rowids:
//!
//! 1. **Rows.** For each query word, the rowids of the FTS5 rows its lookup
//!    rule finds ([`ProbeRows`]): the word table's rows of its word
//!    alternatives (which also tell its text classes, `rowid % 4`), and
//!    with `full-trigrams` the full-trigram table's segments and the word
//!    rows of its identifier phrase. One statement per table returns them
//!    as one `group_concat` string, so FTS5 decodes its doclists in C and
//!    nothing is joined per row. The rows are of every tenant and source;
//!    the tenant and source are applied through the segments of the records
//!    read in step 2. The phrase of the whole query is read the same way.
//! 2. **Records, most recent first, until the cap.** Unless the smallest
//!    word is rare (no more segments than a page), the tenant's coding
//!    entries are read in recency order, a page at a time, from
//!    `idx_chat_sessions_coding_recency` (which holds every column the read
//!    needs, so it reads no table page), with their segment ids (one keyed
//!    read of `history_segments` per page), and a record is a candidate
//!    when every word's rows hold one of its segments. The read stops once
//!    `cap + 1` candidates are found (the extra one says the result was
//!    truncated), so for words that many records hold it reads about `cap`
//!    records rather than all of them. When the candidates are sparse, so
//!    that at the density seen so far the walk would read more records
//!    than [`WALK_COST_RATIO`] times the smallest word's segments, the
//!    smallest word's records are found from its segments instead: read by
//!    id when they are no more than a page, otherwise by going on with the
//!    walk over the index alone, keeping only them and reading their
//!    segments.
//! 3. **Evidence.** A candidate's classes for each word and for the phrase
//!    are read from the rows of step 1 over its segments, in memory: the
//!    ranking needs no further statement.
//!
//! What a search finds and how it ranks are unchanged: the candidates are
//! the lookup rule's (`super::segments`), filtered by tenant, source and
//! agent, and the most recent `cap` of them are ranked as before. The
//! count a search reports as its candidates is at most `cap + 1`.
//!
//! While a store is upgraded from the previous segment format
//! (`super::fts_segment_upgrade`), each word's rows are read from the
//! previous format's word table too, a record's segments carry their format,
//! and a segment in the previous format is matched and ranked from those rows
//! ([`ProbeRows::finds_previous`], [`ProbeRows::classes_previous`]). The
//! caller reads everything in one snapshot.
//!
//! What still grows with the store: the FTS5 rows of step 1 are all read
//! (a word held by every record costs a few rows per record, decoded by
//! FTS5 in C, and a substring's trigram doclists are read whole by FTS5's
//! phrase match), and when the walk switches, the smallest word's segments
//! are each mapped to their record. What is read per record is bounded by
//! the cap, or by the smallest word's records when it is cheaper.

use std::collections::BTreeSet;

use sqlx::{AnyConnection, Row as _};

use super::fts_segment_upgrade::{NEUTRAL_CLASSES, PREVIOUS_WORDS};
use super::fts_segments::word_alternatives;
use super::query::fts_string;
use super::segments::{ClassMask, HistoryIndexFeatures, WORD_ROWS_PER_SEGMENT, WordProbe};
use crate::chat_history::session_index::{IndexCandidate, IndexEvidence, index_rank};
use crate::chat_history::{ChatHistoryResult, parse_chat_timestamp};

/// Records read per page of the recency walk.
const WALK_PAGE: usize = 1_024;

/// Ids per `IN (…)` list (well under SQLite's bound variables).
const ID_CHUNK: usize = 500;

/// How many records the walk with segments reads for the cost of mapping
/// one of the smallest word's segments to its record: the walk goes on
/// while the records it still expects to read are fewer than this many
/// times the smallest word's segments. Chosen by measurement on an
/// invented corpus of 34,000 sessions (2026-11-26, load average 20 to 30):
/// of the ratios 1, 2 and 8, 1 gave the lowest p95 in the substring
/// classes (372 ms worst against 888 and 662 ms). A page of 1,024 records
/// with its segments costs about 30 ms before its pages are cached (7 to
/// 10 ms after), mapping a segment to its record up to about 70 µs (a
/// table page each, `history_segments` being far larger than SQLite's page
/// cache); the walk with segments also pages in what later reads use.
const WALK_COST_RATIO: usize = 1;

/// The rowids of the FTS5 rows that find one query word, ascending.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProbeRows {
    /// The word-table rows of the word's alternatives (the word, its
    /// vocabulary terms, its identifier phrase): which classes hold it, and
    /// without the substring rule also where the lookup rule finds it.
    words: Vec<i64>,
    /// With the substring rule (`full-trigrams`, a word with a trigram):
    /// the segments whose full-trigram row holds it, and the word-table rows
    /// of its identifier phrase, which find it too.
    substring: Option<(Vec<i64>, Vec<i64>)>,
    /// While a store is upgraded from the previous segment format: the rows
    /// of the previous format's word table, for the segments still in it.
    previous: Option<PreviousRows>,
}

/// The rows of the previous format's word table that find one query word:
/// one row per segment, its rowid the segment (`super::fts_segment_upgrade`),
/// ascending.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PreviousRows {
    /// The segments whose row holds one of the word's alternatives.
    words: Vec<i64>,
    /// With the substring rule: the segments whose row holds the word's
    /// identifier phrase.
    phrase: Vec<i64>,
}

impl ProbeRows {
    /// Whether the lookup rule finds the word in segment `seg` (in the
    /// current format).
    pub(crate) fn finds(&self, seg: i64) -> bool {
        match &self.substring {
            Some((segments, phrase_rows)) => {
                segments.binary_search(&seg).is_ok() || classes_in(phrase_rows, seg) != 0
            }
            None => classes_in(&self.words, seg) != 0,
        }
    }

    /// Whether the lookup rule finds the word in segment `seg`, a segment in
    /// the previous format: the same rule over the previous word table's
    /// rows (the full-trigram table is the same in both formats).
    pub(crate) fn finds_previous(&self, seg: i64) -> bool {
        let Some(previous) = &self.previous else {
            return false;
        };
        match &self.substring {
            Some((segments, _)) => {
                segments.binary_search(&seg).is_ok() || previous.phrase.binary_search(&seg).is_ok()
            }
            None => previous.words.binary_search(&seg).is_ok(),
        }
    }

    /// The classes of segment `seg` whose word rows hold the word.
    pub(crate) fn classes(&self, seg: i64) -> ClassMask {
        classes_in(&self.words, seg)
    }

    /// The classes segment `seg`, in the previous format, is ranked as for
    /// the word: [`NEUTRAL_CLASSES`] when its word row holds it (the row
    /// tells no class), none otherwise.
    pub(crate) fn classes_previous(&self, seg: i64) -> ClassMask {
        match &self.previous {
            Some(previous) if previous.words.binary_search(&seg).is_ok() => NEUTRAL_CLASSES,
            _ => 0,
        }
    }

    /// The segments the lookup rule finds the word in, ascending: those of
    /// either format, with [`Self::segment_lists`]'s caveat.
    pub(crate) fn segments(&self) -> Vec<i64> {
        let (any, previous) = self.segment_lists();
        let mut out: Vec<i64> = any.into_iter().chain(previous).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The segments the lookup rule finds the word in, as two lists: those
    /// found by rows that hold for a segment of either format (the current
    /// word table holds rows of current-format segments only, and the
    /// full-trigram table is the same in both), and those found by the
    /// previous word table, which count only for a segment still in the
    /// previous format (its rows of a record rebuilt or removed since are
    /// left until the table is dropped).
    pub(crate) fn segment_lists(&self) -> (Vec<i64>, Vec<i64>) {
        let mut any: Vec<i64> = match &self.substring {
            Some((segments, phrase_rows)) => segments
                .iter()
                .copied()
                .chain(phrase_rows.iter().map(|row| row / WORD_ROWS_PER_SEGMENT))
                .collect(),
            None => self.words.iter().map(|row| row / WORD_ROWS_PER_SEGMENT).collect(),
        };
        any.sort_unstable();
        any.dedup();
        let mut previous: Vec<i64> = match (&self.previous, &self.substring) {
            (None, _) => Vec::new(),
            (Some(previous), Some(_)) => previous.phrase.clone(),
            (Some(previous), None) => previous.words.clone(),
        };
        previous.retain(|seg| any.binary_search(seg).is_err());
        (any, previous)
    }
}

/// The rows that hold the whole query as a phrase, for the phrase flag of
/// the ranking: the current word table's, and while a store is upgraded the
/// previous one's (segments).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PhraseRows {
    current: Vec<i64>,
    previous: Vec<i64>,
}

/// The classes of segment `seg` among the word-table rows `rows`
/// (ascending): rows `seg * 4` to `seg * 4 + 3`, one per class
/// (`super::segments::word_rowid`).
fn classes_in(rows: &[i64], seg: i64) -> ClassMask {
    let first = seg * WORD_ROWS_PER_SEGMENT;
    let start = rows.partition_point(|row| *row < first);
    rows[start..]
        .iter()
        .take_while(|row| **row < first + WORD_ROWS_PER_SEGMENT)
        .fold(0, |mask, row| mask | (1 << (row - first)))
}

/// The rowids of `table` (an FTS5 table) matching `expression`, ascending.
/// One statement and one value: FTS5 reads its doclists and SQLite joins the
/// rowids into a string, so no row is returned or joined one at a time.
async fn matching_rowids(
    conn: &mut AnyConnection,
    table: &str,
    expression: &str,
) -> ChatHistoryResult<Vec<i64>> {
    let joined: Option<String> = sqlx::query(&format!(
        "SELECT group_concat(rowid) AS ids FROM {table} WHERE {table} MATCH ?"
    ))
    .bind(expression)
    .fetch_one(&mut *conn)
    .await?
    .try_get("ids")?;
    let mut rows = parse_rowids(joined.as_deref().unwrap_or_default())?;
    rows.sort_unstable();
    rows.dedup();
    Ok(rows)
}

/// The rowids of a `group_concat` (comma-separated integers).
fn parse_rowids(joined: &str) -> ChatHistoryResult<Vec<i64>> {
    if joined.is_empty() {
        return Ok(Vec::new());
    }
    joined
        .split(',')
        .map(|id| {
            id.parse::<i64>().map_err(|error| {
                crate::chat_history::ChatHistoryError::InvalidArgument(format!(
                    "an FTS5 rowid did not parse: {error}"
                ))
            })
        })
        .collect()
}

/// The rows that find `probe` (with its vocabulary `expansion`) under the
/// lookup rule of `features` (`super::segments`): with `full-trigrams` a
/// word of three or more characters is a substring of a segment's title or
/// body (`history_subs`) or its identifier phrase is a phrase of the word
/// table; otherwise it is one of its word alternatives in the word table.
///
/// With `previous` (an upgrade from the previous segment format is in
/// progress), the same rows of the previous format's word table too.
pub(crate) async fn probe_rows(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    probe: &WordProbe,
    expansion: &[String],
    previous: bool,
) -> ChatHistoryResult<ProbeRows> {
    let alternatives = word_alternatives(probe, expansion);
    let words = matching_rowids(conn, "history_words", &alternatives).await?;
    let substring_rule = features.full_trigrams && probe.has_trigrams();
    let substring = if substring_rule {
        let segments = matching_rowids(conn, "history_subs", &fts_string(&probe.word)).await?;
        let phrase_rows = match &probe.part_phrase {
            Some(phrase) => matching_rowids(conn, "history_words", &fts_string(phrase)).await?,
            None => Vec::new(),
        };
        Some((segments, phrase_rows))
    } else {
        None
    };
    let previous = if previous {
        let words = matching_rowids(conn, PREVIOUS_WORDS, &alternatives).await?;
        let phrase = match (&probe.part_phrase, substring_rule) {
            (Some(phrase), true) => {
                matching_rowids(conn, PREVIOUS_WORDS, &fts_string(phrase)).await?
            }
            _ => Vec::new(),
        };
        Some(PreviousRows { words, phrase })
    } else {
        None
    };
    Ok(ProbeRows {
        words,
        substring,
        previous,
    })
}

/// The word-table rows holding `phrase` (the whole query), for the phrase
/// flag of the ranking; with `previous`, the previous format's too.
pub(crate) async fn phrase_rows(
    conn: &mut AnyConnection,
    phrase: &str,
    previous: bool,
) -> ChatHistoryResult<PhraseRows> {
    let expression = fts_string(phrase);
    Ok(PhraseRows {
        current: matching_rowids(conn, "history_words", &expression).await?,
        previous: if previous {
            matching_rowids(conn, PREVIOUS_WORDS, &expression).await?
        } else {
            Vec::new()
        },
    })
}

/// What a lookup reads of a record: its row's columns in the clear and its
/// segments.
struct RecordRow {
    session_id: String,
    updated_at: String,
    agent: String,
    /// Its segments in the current format.
    segments: Vec<i64>,
    /// Its segments in the previous format (none once it is rebuilt; a
    /// record is never in both, `super::fts_segment_upgrade`).
    previous: Vec<i64>,
}

impl RecordRow {
    fn has_segments(&self) -> bool {
        !self.segments.is_empty() || !self.previous.is_empty()
    }
}

/// Which records a lookup reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LookupScope<'a> {
    pub(crate) org_id: &'a str,
    pub(crate) source: &'a str,
    /// The query's agent filter (a record's `provider`).
    pub(crate) agent: Option<&'a str>,
}

/// The columns a lookup reads of a record. Its segments are read apart
/// ([`attach_segments`]): as a correlated subquery per record they cost
/// about 0.3 ms a record when the records are listed by id (measured
/// 2026-11-26), where one keyed read per list costs about 0.01 ms.
const RECORD_COLUMNS: &str =
    "c.session_id AS session_id, c.updated_at AS updated_at, c.provider AS provider";

/// The filter of the scope's records: the tenant's indexed coding entries,
/// of the agent when the query names one. `by_id` is for a read of listed
/// ids: the tenant's and the kind's terms are then written `+c.org_id` and
/// `+c.session_kind`, which keeps SQLite from serving them with an index
/// on the tenant (a scan of the whole tenant for every list) instead of
/// looking each id up by its key
/// (<https://sqlite.org/optoverview.html#disqualifying_where_clause_terms_using_unary_>).
fn record_filter(scope: &LookupScope<'_>, by_id: bool) -> String {
    let plus = if by_id { "+" } else { "" };
    let mut filter = format!(
        "{plus}c.org_id = ? AND {plus}c.session_kind = 'coding' \
         AND c.index_source_seq IS NOT NULL"
    );
    if scope.agent.is_some() {
        filter.push_str(" AND c.provider = ?");
    }
    filter
}

fn record_of(row: &sqlx::any::AnyRow) -> ChatHistoryResult<RecordRow> {
    Ok(RecordRow {
        session_id: row.try_get("session_id")?,
        updated_at: row.try_get("updated_at")?,
        agent: row.try_get("provider")?,
        segments: Vec::new(),
        previous: Vec::new(),
    })
}

/// Fill in the segments of `records`, one read of `history_segments` per
/// list of ids, served by its key on `(session_id, turn_start)` alone (the
/// segment id is its rowid, so no table page is read). The records are the
/// scope's (`chat_sessions` rows of its tenant), and a record's id names
/// its segments only (the table's key is the record id, an adapter
/// conversation's segments are keyed `conversation:<id>`), so the tenant
/// and source need no second check here. Checking them in the statement
/// made SQLite serve it with `idx_history_segments_org` instead, scanning
/// the tenant's segments once per list: about 130 µs a record at 34,000
/// sessions (measured 2026-11-26), growing with the store.
async fn attach_segments(
    conn: &mut AnyConnection,
    records: &mut [RecordRow],
) -> ChatHistoryResult<()> {
    let mut by_id: std::collections::HashMap<String, (Vec<i64>, Vec<i64>)> =
        std::collections::HashMap::with_capacity(records.len());
    let previous_format = i64::from(super::fts_segment_upgrade::PREVIOUS_FORMAT);
    for chunk in records.chunks(ID_CHUNK) {
        let sql = format!(
            "SELECT session_id, seg, format FROM history_segments WHERE session_id IN ({})",
            vec!["?"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql);
        for record in chunk {
            query = query.bind(record.session_id.as_str());
        }
        for row in query.fetch_all(&mut *conn).await? {
            let entry = by_id.entry(row.try_get::<String, _>("session_id")?).or_default();
            let seg = row.try_get::<i64, _>("seg")?;
            if row.try_get::<i64, _>("format")? == previous_format {
                entry.1.push(seg);
            } else {
                entry.0.push(seg);
            }
        }
    }
    for record in records.iter_mut() {
        let (segments, previous) = by_id.remove(&record.session_id).unwrap_or_default();
        record.segments = segments;
        record.previous = previous;
    }
    Ok(())
}

/// One page of the recency walk: the scope's records after `after` (the
/// last record of the previous page, by `updated_at` descending then id),
/// at most `limit`, without their segments ([`attach_segments`]). Served
/// by `idx_chat_sessions_coding_recency` alone.
async fn walk_page(
    conn: &mut AnyConnection,
    scope: &LookupScope<'_>,
    after: Option<&(String, String)>,
    limit: usize,
) -> ChatHistoryResult<Vec<RecordRow>> {
    // `updated_at <= ?` keeps the index range; the tie at the cursor's
    // timestamp is cut by the id.
    let keyset = if after.is_some() {
        " AND c.updated_at <= ? AND NOT (c.updated_at = ? AND c.session_id <= ?)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT {RECORD_COLUMNS} FROM chat_sessions c WHERE {}{keyset} \
         ORDER BY c.updated_at DESC, c.session_id ASC LIMIT ?",
        record_filter(scope, false)
    );
    let mut query = sqlx::query(&sql).bind(scope.org_id);
    if let Some(agent) = scope.agent {
        query = query.bind(agent);
    }
    if let Some((updated_at, session_id)) = after {
        query = query
            .bind(updated_at.as_str())
            .bind(updated_at.as_str())
            .bind(session_id.as_str());
    }
    query = query.bind(i64::try_from(limit).unwrap_or(i64::MAX));
    query.fetch_all(&mut *conn).await?.iter().map(record_of).collect()
}

/// The ids of the scope's records holding one of `segments` (of either
/// format), or one of `previous` still in the previous format
/// ([`ProbeRows::segment_lists`]).
async fn sessions_of_segments(
    conn: &mut AnyConnection,
    scope: &LookupScope<'_>,
    (segments, previous): &(Vec<i64>, Vec<i64>),
) -> ChatHistoryResult<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for (list, rule) in [(segments, ""), (previous, " AND format = 2")] {
        for chunk in list.chunks(ID_CHUNK) {
            // `+org_id` and `+source`: each listed segment is looked up by
            // its key, not found by scanning the tenant's segments (see
            // [`record_filter`]).
            let sql = format!(
                "SELECT DISTINCT session_id FROM history_segments \
                 WHERE +org_id = ? AND +source = ?{rule} AND seg IN ({})",
                vec!["?"; chunk.len()].join(", ")
            );
            let mut query = sqlx::query(&sql).bind(scope.org_id).bind(scope.source);
            for seg in chunk {
                query = query.bind(*seg);
            }
            for row in query.fetch_all(&mut *conn).await? {
                ids.insert(row.try_get::<String, _>("session_id")?);
            }
        }
    }
    Ok(ids)
}

/// The scope's records of `ids` (without their segments).
async fn records_by_id(
    conn: &mut AnyConnection,
    scope: &LookupScope<'_>,
    ids: &[String],
) -> ChatHistoryResult<Vec<RecordRow>> {
    let mut records = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(ID_CHUNK) {
        let sql = format!(
            "SELECT {RECORD_COLUMNS} FROM chat_sessions c WHERE {} AND c.session_id IN ({})",
            record_filter(scope, true),
            vec!["?"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql).bind(scope.org_id);
        if let Some(agent) = scope.agent {
            query = query.bind(agent);
        }
        for id in chunk {
            query = query.bind(id.as_str());
        }
        for row in query.fetch_all(&mut *conn).await? {
            records.push(record_of(&row)?);
        }
    }
    Ok(records)
}

/// Whether every word's rows find one of `record`'s segments, each by the
/// rows of its format.
fn is_candidate(record: &RecordRow, probes: &[ProbeRows]) -> bool {
    probes.iter().all(|rows| {
        record.segments.iter().any(|seg| rows.finds(*seg))
            || record.previous.iter().any(|seg| rows.finds_previous(*seg))
    })
}

/// The order the cap keeps: the most recently updated first, then the id
/// (`chat_history::session_index::capped_candidates`).
fn recency_order(a: &RecordRow, b: &RecordRow) -> std::cmp::Ordering {
    parse_chat_timestamp(&b.updated_at)
        .cmp(&parse_chat_timestamp(&a.updated_at))
        .then_with(|| a.session_id.cmp(&b.session_id))
}

/// The candidates of a query whose words' rows are `probes` and whose
/// phrase's rows are `phrase`, in `scope`: the most recently updated first,
/// at most `cap + 1` of them (so a caller that keeps `cap` knows whether
/// there were more), each ranked ([`index_rank`]) from the classes of its
/// segments. See the module documentation for how the read is bounded.
pub(crate) async fn bounded_candidates(
    conn: &mut AnyConnection,
    scope: &LookupScope<'_>,
    probes: &[ProbeRows],
    phrase: &PhraseRows,
    cap: usize,
) -> ChatHistoryResult<Vec<IndexCandidate>> {
    bounded_candidates_paged(conn, scope, probes, phrase, cap, WALK_PAGE).await
}

/// [`bounded_candidates`] with walk pages of `page` records (tests use
/// small pages to reach the walk and its switch with few records).
async fn bounded_candidates_paged(
    conn: &mut AnyConnection,
    scope: &LookupScope<'_>,
    probes: &[ProbeRows],
    phrase: &PhraseRows,
    cap: usize,
    page_size: usize,
) -> ChatHistoryResult<Vec<IndexCandidate>> {
    let page_size = page_size.max(1);
    let want = cap.saturating_add(1);
    // The smallest word's segments: every candidate holds one of them.
    let Some(smallest) = probes
        .iter()
        .map(ProbeRows::segment_lists)
        .min_by_key(|(any, previous)| any.len() + previous.len())
    else {
        return Ok(Vec::new());
    };
    let smallest_len = smallest.0.len() + smallest.1.len();
    if smallest_len == 0 {
        return Ok(Vec::new());
    }
    let single = probes.len() == 1;
    let mut candidates: Vec<RecordRow> = Vec::new();
    let mut walked: BTreeSet<String> = BTreeSet::new();
    let mut after: Option<(String, String)> = None;
    // Phase 1, the walk with every page's segments (module documentation,
    // step 2): unless the smallest word is rare, read records in recency
    // order and check them, until `want` are found or the walk, at the
    // density of candidates it has seen, would read more records than the
    // smallest word has segments. Then the smallest word's own records
    // are the cheaper read of the rest (phase 2).
    if smallest_len > page_size {
        loop {
            let mut page = walk_page(conn, scope, after.as_ref(), page_size).await?;
            let last = page.len() < page_size;
            after = page.last().map(|r| (r.updated_at.clone(), r.session_id.clone()));
            walked.extend(page.iter().map(|record| record.session_id.clone()));
            attach_segments(conn, &mut page).await?;
            candidates.extend(page.into_iter().filter(|record| is_candidate(record, probes)));
            if candidates.len() >= want || last {
                return Ok(ranked(candidates, probes, phrase, want));
            }
            // Records still to read for `want` at the density seen so far,
            // against what finding the smallest word's records would cost
            // ([`WALK_COST_RATIO`]).
            let still =
                (want - candidates.len()).saturating_mul(walked.len()) / candidates.len().max(1);
            if still > smallest_len.saturating_mul(WALK_COST_RATIO) {
                break;
            }
        }
    }
    // Phase 2: the smallest word's records not walked yet.
    let mut ids = sessions_of_segments(conn, scope, &smallest).await?;
    ids.retain(|id| !walked.contains(id));
    if ids.len() <= page_size {
        // Few: read them by id.
        let ids: Vec<String> = ids.into_iter().collect();
        let mut records = records_by_id(conn, scope, &ids).await?;
        attach_segments(conn, &mut records).await?;
        candidates.extend(records.into_iter().filter(|record| is_candidate(record, probes)));
    } else {
        // Many: go on walking, over the index alone, keeping those records;
        // their segments are read a page at a time to check the other
        // words, or, with one word, only for the `want` kept (every one of
        // its records is a candidate).
        let mut seen = 0usize;
        loop {
            let mut page = walk_page(conn, scope, after.as_ref(), page_size).await?;
            let last = page.len() < page_size;
            after = page.last().map(|r| (r.updated_at.clone(), r.session_id.clone()));
            page.retain(|record| ids.contains(&record.session_id));
            seen += page.len();
            if single {
                candidates.extend(page);
            } else {
                attach_segments(conn, &mut page).await?;
                candidates.extend(page.into_iter().filter(|record| is_candidate(record, probes)));
            }
            if candidates.len() >= want || last || seen >= ids.len() {
                break;
            }
        }
        if single {
            // The walk's candidates came first and have their segments.
            let (with, mut without): (Vec<RecordRow>, Vec<RecordRow>) =
                candidates.into_iter().partition(RecordRow::has_segments);
            without.truncate(want.saturating_sub(with.len()));
            attach_segments(conn, &mut without).await?;
            candidates = with;
            candidates.extend(without);
        }
    }
    Ok(ranked(candidates, probes, phrase, want))
}

/// `candidates` in recency order, at most `want`, each ranked from the
/// classes of its segments.
///
/// A record in the previous format is ranked from the previous word table's
/// rows, each word it holds as [`NEUTRAL_CLASSES`] (the evidence that format
/// lacks takes the neutral value), and by the same ranker.
fn ranked(
    mut candidates: Vec<RecordRow>,
    probes: &[ProbeRows],
    phrase: &PhraseRows,
    want: usize,
) -> Vec<IndexCandidate> {
    candidates.sort_by(recency_order);
    candidates.truncate(want);
    candidates
        .into_iter()
        .map(|record| {
            let previous_phrase =
                record.previous.iter().any(|seg| phrase.previous.binary_search(seg).is_ok());
            let evidence = IndexEvidence {
                words: probes
                    .iter()
                    .map(|rows| {
                        record.segments.iter().fold(0, |mask, seg| mask | rows.classes(*seg))
                            | record
                                .previous
                                .iter()
                                .fold(0, |mask, seg| mask | rows.classes_previous(*seg))
                    })
                    .collect(),
                phrase: record
                    .segments
                    .iter()
                    .fold(0, |mask, seg| mask | classes_in(&phrase.current, *seg))
                    | if previous_phrase { NEUTRAL_CLASSES } else { 0 },
            };
            IndexCandidate {
                rank: index_rank(&evidence),
                session_id: record.session_id,
                updated_at: record.updated_at,
                agent: record.agent,
            }
        })
        .collect()
}

/// Whether the scope's tenant and source hold one of the segments a word's
/// `rows` find it in (for the did-you-mean rule: a word no entry of the
/// tenant holds gets suggestions), each by the rows of its format.
pub(crate) async fn scope_holds_any(
    conn: &mut AnyConnection,
    scope: &LookupScope<'_>,
    rows: &ProbeRows,
) -> ChatHistoryResult<bool> {
    let (segments, previous) = rows.segment_lists();
    for (list, rule) in [(&segments, ""), (&previous, " AND format = 2")] {
        for chunk in list.chunks(ID_CHUNK) {
            let sql = format!(
                "SELECT 1 AS one FROM history_segments \
                 WHERE +org_id = ? AND +source = ?{rule} AND seg IN ({}) LIMIT 1",
                vec!["?"; chunk.len()].join(", ")
            );
            let mut query = sqlx::query(&sql).bind(scope.org_id).bind(scope.source);
            for seg in chunk {
                query = query.bind(*seg);
            }
            if query.fetch_optional(&mut *conn).await?.is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_segments_classes_are_its_four_rows() {
        // Segment 5's rows are 20..=23; 19 and 24 belong to its neighbours.
        let rows = [19, 20, 22, 24];
        assert_eq!(classes_in(&rows, 5), 0b0101);
        assert_eq!(classes_in(&rows, 4), 0b1000);
        assert_eq!(classes_in(&rows, 6), 0b0001);
        assert_eq!(classes_in(&rows, 7), 0);
        assert_eq!(classes_in(&[], 7), 0);
    }

    #[test]
    fn the_substring_rule_finds_by_segment_or_identifier_phrase() {
        let rows = ProbeRows {
            words: vec![8, 13],
            substring: Some((vec![2, 9], vec![12])),
            previous: None,
        };
        // Found by the full-trigram table, by the identifier phrase (row 12
        // is segment 3's), not by the word rows alone (row 8, segment 2, is
        // found through the trigram table anyway; segment 3 via the phrase).
        assert!(rows.finds(2));
        assert!(rows.finds(9));
        assert!(rows.finds(3));
        assert!(!rows.finds(4));
        assert_eq!(rows.segments(), vec![2, 3, 9]);
        // The classes are the word rows' whatever found the word.
        assert_eq!(rows.classes(2), 0b0001);
        assert_eq!(rows.classes(3), 0b0010);
        assert_eq!(rows.classes(9), 0);
    }

    #[test]
    fn without_the_substring_rule_the_word_rows_find_the_word() {
        let rows = ProbeRows {
            words: vec![1, 3, 17],
            substring: None,
            previous: None,
        };
        assert!(rows.finds(0));
        assert!(rows.finds(4));
        assert!(!rows.finds(1));
        assert_eq!(rows.segments(), vec![0, 4]);
    }

    /// The tenant of the store tests.
    const ORG: &str = "00000000-0000-4000-8000-00000000000a";

    /// A store of `count` coding entries of `ORG`, entry `n` updated `n`
    /// minutes into the day (so the highest `n` is the most recent), with
    /// the agent `["alpha", "beta"][n % 2]`. Every entry holds `zebra`;
    /// every third one holds `quokka` too, in a tool result (an observed
    /// turn), and the title of every fifth one holds `quokka`; every
    /// eleventh one holds `narwhal`, the rare word.
    async fn store_of(
        count: usize,
    ) -> (tempfile::TempDir, super::super::fts_store::Fts5HistoryStore) {
        use crate::IndexedTurnKind;
        use crate::chat_history::session_index::{
            PreparedSessionIndex, SessionIndexDocument, SessionIndexEntry, SessionIndexMetadata,
            entry_payload,
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let store = super::super::fts_store::Fts5HistoryStore::open(
            &dir.path().join("history.sqlite"),
            ah_vault_crypto::SymmetricKey::from_bytes([0x3C; 32]),
        )
        .await
        .expect("open the store");
        store
            .apply_index_features(HistoryIndexFeatures::default())
            .await
            .expect("features");
        for n in 0..count {
            let updated_at = format!("2026-11-26T{:02}:{:02}:00.000Z", n / 60, n % 60);
            let title = if n % 5 == 0 {
                "quokka entry"
            } else {
                "plain entry"
            };
            let mut doc = SessionIndexDocument {
                org_id: ORG.to_string(),
                session_id: format!("00000000-0000-4000-8000-{n:012}"),
                metadata: SessionIndexMetadata {
                    title: title.to_string(),
                    agent: ["alpha", "beta"][n % 2].to_string(),
                    created_at: updated_at.clone(),
                    updated_at,
                    ..SessionIndexMetadata::default()
                },
                ..Default::default()
            };
            doc.entries.push(SessionIndexEntry {
                event_idx: Some(0),
                kind: IndexedTurnKind::UserMessage,
                text: "the zebra crossed".to_string(),
                created_at: None,
            });
            if n % 3 == 0 {
                doc.entries.push(SessionIndexEntry {
                    event_idx: Some(1),
                    kind: IndexedTurnKind::ToolResult,
                    text: "a quokka appeared".to_string(),
                    created_at: None,
                });
            }
            if n % 11 == 0 {
                doc.entries.push(SessionIndexEntry {
                    event_idx: Some(2),
                    kind: IndexedTurnKind::AssistantMessage,
                    text: "a narwhal surfaced".to_string(),
                    created_at: None,
                });
            }
            store
                .put_entry(&PreparedSessionIndex {
                    org_id: ORG.to_string(),
                    session_id: doc.session_id.clone(),
                    payload: entry_payload(&doc),
                    sealed: None,
                    tokens: Vec::new(),
                    plain_tokens: Vec::new(),
                    source_seq: 0,
                })
                .await
                .expect("write an entry");
        }
        (dir, store)
    }

    /// Whatever the walk's page size, the lookup returns the most recent
    /// `cap + 1` candidates of the scope, each with the same rank: the walk,
    /// its switch to reading the rare word's records, and that read alone
    /// agree with one another and with the candidates counted by hand.
    #[tokio::test]
    async fn the_walk_and_the_segment_read_find_the_same_most_recent_candidates() {
        let count = 45;
        let (_dir, store) = store_of(count).await;
        let features = store.index_features();
        let mut conn = store.pool().acquire().await.expect("connection");
        let probe = |word: &str| WordProbe {
            word: word.to_string(),
            part_phrase: None,
        };
        let zebra = probe_rows(&mut conn, features, &probe("zebra"), &[], false)
            .await
            .expect("rows");
        let quokka = probe_rows(&mut conn, features, &probe("quokka"), &[], false)
            .await
            .expect("rows");
        let narwhal = probe_rows(&mut conn, features, &probe("narwhal"), &[], false)
            .await
            .expect("rows");
        // Every read is reached across the page sizes below: the walk with
        // segments (any word with more segments than a page), its switch to
        // the smallest word's records, those read by id (when no more than
        // a page) and the walk over the index that keeps them (when more).
        assert!(narwhal.segments().len() > 2 && narwhal.segments().len() < 1_024);
        assert!(zebra.segments().len() > 4);
        let phrase = phrase_rows(&mut conn, "zebra quokka", false).await.expect("phrase");
        let id = |n: usize| format!("00000000-0000-4000-8000-{n:012}");
        for agent in [None, Some("beta")] {
            let scope = LookupScope {
                org_id: ORG,
                source: super::super::fts_segments::CODING_SOURCE,
                agent,
            };
            for (probes, holds) in [
                (vec![zebra.clone()], (|_n: usize| true) as fn(usize) -> bool),
                (vec![zebra.clone(), quokka.clone()], |n| {
                    n % 3 == 0 || n % 5 == 0
                }),
                (vec![quokka.clone()], |n| n % 3 == 0 || n % 5 == 0),
                (vec![narwhal.clone()], |n| n % 11 == 0),
                (vec![zebra.clone(), narwhal.clone()], |n| n % 11 == 0),
                (vec![quokka.clone(), narwhal.clone()], |n| {
                    n % 11 == 0 && (n % 3 == 0 || n % 5 == 0)
                }),
            ] {
                let expected: Vec<String> = (0..count)
                    .rev()
                    .filter(|n| holds(*n) && agent.is_none_or(|a| a == ["alpha", "beta"][n % 2]))
                    .map(id)
                    .collect();
                for cap in [0usize, 2, 7, 100] {
                    let mut ranked: Option<Vec<IndexCandidate>> = None;
                    for page in [1usize, 2, 4, 1_024] {
                        let found = bounded_candidates_paged(
                            &mut conn, &scope, &probes, &phrase, cap, page,
                        )
                        .await
                        .expect("lookup");
                        let ids: Vec<String> = found.iter().map(|c| c.session_id.clone()).collect();
                        let want: Vec<String> = expected.iter().take(cap + 1).cloned().collect();
                        assert_eq!(ids, want, "agent {agent:?} cap {cap} page {page}");
                        match &ranked {
                            None => ranked = Some(found),
                            Some(first) => assert_eq!(first, &found, "page {page}"),
                        }
                    }
                }
            }
        }
        // The evidence: `quokka` is authored text in the titles and
        // observed text in the tool results.
        let scope = LookupScope {
            org_id: ORG,
            source: super::super::fts_segments::CODING_SOURCE,
            agent: None,
        };
        let found = bounded_candidates(
            &mut conn,
            &scope,
            std::slice::from_ref(&quokka),
            &PhraseRows::default(),
            100,
        )
        .await
        .expect("lookup");
        let rank_of = |n: usize| {
            found
                .iter()
                .find(|c| c.session_id == id(n))
                .map(|c| c.rank)
                .expect("a candidate")
        };
        let authored = crate::chat_history::session_index::index_rank(&IndexEvidence {
            words: vec![super::super::segments::TextClass::Authored.bit()],
            phrase: 0,
        });
        let observed = crate::chat_history::session_index::index_rank(&IndexEvidence {
            words: vec![super::super::segments::TextClass::Observed.bit()],
            phrase: 0,
        });
        assert_eq!(rank_of(5), authored);
        assert_eq!(rank_of(3), observed);
        // Another tenant has none of them.
        let other = LookupScope {
            org_id: "00000000-0000-4000-8000-00000000000b",
            ..scope
        };
        assert!(
            bounded_candidates(
                &mut conn,
                &other,
                std::slice::from_ref(&zebra),
                &PhraseRows::default(),
                100
            )
            .await
            .expect("lookup")
            .is_empty()
        );
        assert!(!scope_holds_any(&mut conn, &other, &zebra).await.expect("holds"));
        assert!(scope_holds_any(&mut conn, &scope, &zebra).await.expect("holds"));
        // Close the pool before the process exits: a pool whose SQLCipher
        // connections are still open on their worker threads when the
        // process tears down aborted the test binary ("double free or
        // corruption") once the test had passed.
        drop(conn);
        store.pool().close().await;
    }

    #[test]
    fn rowids_parse_from_a_group_concat() {
        assert_eq!(parse_rowids("").expect("empty"), Vec::<i64>::new());
        assert_eq!(parse_rowids("3,1,2").expect("list"), vec![3, 1, 2]);
        assert!(parse_rowids("3,x").is_err());
    }
}
