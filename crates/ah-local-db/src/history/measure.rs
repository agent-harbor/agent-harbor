// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The index-feature measurement for FSA13's re-run
//! (`specs/Encrypted-Chat-History-Database.md`, "Whether the substring table
//! earns its size", "FSA13's re-run adds option (d)"; the example binary
//! `index_features_measure` runs it).
//!
//! It reads the coding-session entries a server has already imported into
//! its `history.sqlite` (opened read-only, under the history master key),
//! never a native transcript, and builds the session index over the same
//! entries once per option:
//!
//! - (a) `words`;
//! - (b) `words` + `full-trigrams` (the default);
//! - (c) `words` + `vocabulary-trigrams`;
//! - (d) `words` + `identifier-parts`;
//!
//! on SQLite (a fresh `history.sqlite` per option) and, with a PostgreSQL
//! URL, on PostgreSQL (the content store's tables, emptied between options
//! and reindexed before they are measured). For each it reports the bytes of
//! every table and index (SQLite `dbstat`, PostgreSQL
//! `pg_total_relation_size`, `pg_relation_size` and `pg_column_size`), the
//! bytes per session, an optional fleet estimate, and search latency over a
//! fixed set of query classes (words, phrases, prefixes, identifier parts,
//! substrings inside identifiers and paths, typos), with how many queries of
//! each class find fewer sessions than option (b).
//!
//! The query set is drawn from the entries' own text, deterministically, so
//! it means something for the corpus measured; the report prints only
//! numbers and class names, never a query, a word or an id.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_vault_crypto::SymmetricKey;
use sqlx::any::{AnyConnectOptions, AnyPoolOptions};
use sqlx::{AnyPool, Row as _};

use super::fts_store::{Fts5HistoryStore, history_database_key};
use super::pg_session_index::{PgSessionIndex, write_entry};
use super::segments::{HistoryIndexFeatures, render_segment};
use super::sessions::SessionIndexStore;
use crate::chat_history::session_index::{PreparedSessionIndex, SessionIndexQuery};
use crate::chat_history::{ChatConversationPayload, ChatHistoryError, ChatHistoryResult};

/// The tenant the measured entries are written under.
const MEASURE_ORG: &str = "00000000-0000-0000-0000-00000000f513";

/// Queries per class.
const QUERIES_PER_CLASS: usize = 12;

/// A synthetic corpus, measured instead of a server's entries: invented
/// text only, deterministic for a seed, so a store of any size can be built
/// and measured without reading anyone's sessions (FSA13's fleet-size
/// extrapolation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntheticCorpus {
    pub sessions: usize,
    /// Event turns per session.
    pub turns: usize,
    /// About how many bytes of text one tool result holds; the other turns
    /// hold a tenth of it.
    pub result_bytes: usize,
    pub seed: u64,
}

/// What to measure.
#[derive(Debug, Clone)]
pub struct MeasureConfig {
    /// The server's `history.sqlite` (read only); unused with `synthetic`.
    pub source_history: PathBuf,
    /// The history master key (the server's `chat-history.master.key`);
    /// unused with `synthetic`.
    pub master_key: SymmetricKey,
    /// Measure an invented corpus instead of the server's entries.
    pub synthetic: Option<SyntheticCorpus>,
    /// Measure at most this many entries (the most recently updated).
    pub limit: Option<usize>,
    /// A PostgreSQL URL (an ephemeral server: its content store is written
    /// and emptied), or `None` for SQLite only.
    pub postgres_url: Option<String>,
    /// How often each query runs; the latency is over all runs.
    pub repeats: usize,
    /// Sessions in the fleet, for the estimate.
    pub fleet_sessions: Option<u64>,
    /// Where the SQLite stores are built (emptied first).
    pub work_dir: PathBuf,
    /// Only these options (`a` to `d`); `None` for all four. Option (b) is
    /// always built, as the others are compared with it.
    pub only_options: Option<Vec<String>>,
    /// The hits one timed search ranks: what `GET /api/v1/search/sessions`
    /// asks the store for at its default limit of 20 is 80
    /// ([`DEFAULT_PAGE`]). Which sessions an option finds is read with an
    /// untimed ranking of every hit.
    pub page: usize,
    /// Of those, how many a timed search reads the details of, as the route
    /// does for the hits it returns ([`DEFAULT_SHOWN`]).
    pub shown: usize,
}

/// The hits a timed search reads the details of by default: the REST
/// route's default limit.
pub const DEFAULT_SHOWN: usize = 20;

/// The hits a timed search asks for by default: the REST route asks the
/// store for four times its default limit of 20, so that hits the caller may
/// not address can be dropped after ranking.
pub const DEFAULT_PAGE: usize = 80;

/// The hits the untimed search that reads which sessions an option finds
/// asks for: more than any measured store holds.
const EVERY_HIT: usize = 1_000_000;

/// The measured options, in report order.
pub fn options() -> [(&'static str, HistoryIndexFeatures); 4] {
    [
        ("a", HistoryIndexFeatures::WORDS_ONLY),
        ("b", HistoryIndexFeatures::default()),
        (
            "c",
            HistoryIndexFeatures {
                vocabulary_trigrams: true,
                ..HistoryIndexFeatures::WORDS_ONLY
            },
        ),
        (
            "d",
            HistoryIndexFeatures {
                identifier_parts: true,
                ..HistoryIndexFeatures::WORDS_ONLY
            },
        ),
    ]
}

/// The bytes of one table, index or column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Size {
    /// A table, index or `table.column` name (schema names only).
    pub name: String,
    pub bytes: u64,
    /// Whether the option's index is this object (as opposed to the records
    /// it indexes, or an index the option does not use).
    pub index: bool,
}

/// The latency of one query class.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassLatency {
    pub class: &'static str,
    pub queries: usize,
    pub p50: Duration,
    pub p95: Duration,
    pub max: Duration,
    /// Queries with at least one hit.
    pub answered: usize,
    /// Queries that find fewer sessions than option (b).
    pub fewer_than_full: usize,
    /// Queries the store reports as not fully served.
    pub reported_unserved: usize,
    /// Queries that got did-you-mean suggestions.
    pub with_suggestions: usize,
}

/// One option on one backend.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionReport {
    pub backend: &'static str,
    pub option: &'static str,
    pub features: String,
    pub sessions: usize,
    pub sizes: Vec<Size>,
    pub index_bytes: u64,
    pub latencies: Vec<ClassLatency>,
}

/// An entry read from the source.
struct SourceEntry {
    session_id: String,
    payload: ChatConversationPayload,
}

/// The query classes and their queries.
type QuerySet = Vec<(&'static str, Vec<String>)>;

/// Run the measurement.
///
/// # Errors
///
/// The source cannot be opened or read, a store cannot be built, or a
/// query fails.
pub async fn run(config: &MeasureConfig) -> ChatHistoryResult<Vec<OptionReport>> {
    run_reporting(config, |_| {}).await
}

/// [`run`], handing each backend's reports to `reported` as soon as that
/// backend is measured, so a failure on PostgreSQL loses no SQLite numbers.
///
/// # Errors
///
/// As [`run`].
pub async fn run_reporting(
    config: &MeasureConfig,
    mut reported: impl FnMut(&[OptionReport]),
) -> ChatHistoryResult<Vec<OptionReport>> {
    let entries = match config.synthetic {
        Some(corpus) => synthetic_entries(corpus),
        None => read_source(config).await?,
    };
    let queries = query_set(&entries);
    let mut reports = Vec::new();
    let mut full_hits: BTreeMap<(&'static str, usize), BTreeSet<String>> = BTreeMap::new();
    // Option (b) first, so the others can be compared with it.
    let mut order = options().to_vec();
    if let Some(only) = &config.only_options {
        order.retain(|(name, _)| *name == "b" || only.iter().any(|o| o == name));
    }
    order.sort_by_key(|(name, _)| *name != "b");
    let mut sqlite_reports = Vec::new();
    for (name, features) in &order {
        sqlite_reports.push(
            measure_sqlite(config, &entries, &queries, name, *features, &mut full_hits).await?,
        );
    }
    sqlite_reports.sort_by_key(|report| report.option);
    reported(&sqlite_reports);
    reports.extend(sqlite_reports);
    if let Some(url) = &config.postgres_url {
        let mut full_hits: BTreeMap<(&'static str, usize), BTreeSet<String>> = BTreeMap::new();
        let db = crate::Database::open_postgres(
            url,
            &crate::connection::PostgresConfig {
                require_ssl: false,
                ssl_mode: crate::connection::SslMode::Prefer,
                ..Default::default()
            },
        )
        .await
        .map_err(|error| ChatHistoryError::DatabaseOpen(error.to_string()))?;
        let mut pg_reports = Vec::new();
        for (name, features) in &order {
            pg_reports.push(
                measure_postgres(
                    &db,
                    config,
                    &entries,
                    &queries,
                    name,
                    *features,
                    &mut full_hits,
                )
                .await?,
            );
        }
        pg_reports.sort_by_key(|report| report.option);
        reported(&pg_reports);
        reports.extend(pg_reports);
    }
    Ok(reports)
}

/// A small deterministic generator (SplitMix64,
/// <https://prng.di.unimi.it/splitmix64.c>): the corpus must be the same for
/// a seed on every host, and needs no cryptographic quality.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`, skewed towards 0 (a cube of a uniform draw), so a
    /// few words are frequent and most are rare, as in prose and code.
    fn skewed(&mut self, n: usize) -> usize {
        let u = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        ((u * u * u) * n as f64) as usize
    }
}

/// The invented vocabulary: pronounceable words of two to five syllables.
fn synthetic_vocabulary(rng: &mut SplitMix, size: usize) -> Vec<String> {
    const ONSETS: [&str; 12] = ["b", "d", "f", "g", "k", "l", "m", "n", "p", "r", "s", "t"];
    const VOWELS: [&str; 5] = ["a", "e", "i", "o", "u"];
    let mut words = BTreeSet::new();
    while words.len() < size {
        let syllables = 2 + (rng.next() % 4) as usize;
        let mut word = String::new();
        for _ in 0..syllables {
            word.push_str(ONSETS[(rng.next() % 12) as usize]);
            word.push_str(VOWELS[(rng.next() % 5) as usize]);
        }
        words.insert(word);
    }
    // A fixed order, shuffled so frequency does not follow the alphabet.
    let mut words: Vec<String> = words.into_iter().collect();
    for i in (1..words.len()).rev() {
        let j = (rng.next() % (i as u64 + 1)) as usize;
        words.swap(i, j);
    }
    words
}

/// About `bytes` of invented text: words, with an identifier
/// (`snake_case`, `camelCase`, a path) every few words.
fn synthetic_text(rng: &mut SplitMix, vocabulary: &[String], bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 64);
    let word = |rng: &mut SplitMix| vocabulary[rng.skewed(vocabulary.len())].clone();
    while text.len() < bytes {
        if !text.is_empty() {
            text.push(if rng.next().is_multiple_of(12) {
                '\n'
            } else {
                ' '
            });
        }
        match rng.next() % 10 {
            0 => text.push_str(&format!("{}_{}", word(rng), word(rng))),
            1 => {
                let (a, b) = (word(rng), word(rng));
                let mut chars = b.chars();
                let first = chars.next().map(|c| c.to_ascii_uppercase()).unwrap_or('X');
                text.push_str(&format!("{a}{first}{}", chars.as_str()));
            }
            2 => text.push_str(&format!("src/{}/{}.rs", word(rng), word(rng))),
            _ => text.push_str(&word(rng)),
        }
    }
    text
}

/// The entries of `corpus`, most recently updated first, as the index would
/// render them from recordings.
fn synthetic_entries(corpus: SyntheticCorpus) -> Vec<SourceEntry> {
    use crate::IndexedTurnKind;
    use crate::chat_history::session_index::{SessionIndexEntry, SessionIndexMetadata};
    let mut rng = SplitMix(corpus.seed);
    let vocabulary = synthetic_vocabulary(&mut rng, 40_000);
    let small = (corpus.result_bytes / 10).max(16);
    let mut entries = Vec::with_capacity(corpus.sessions);
    for n in 0..corpus.sessions {
        let session_id = format!("00000000-0000-4000-8000-{n:012}");
        // Newest first: session 0 is the most recently updated.
        let minutes = corpus.sessions - n;
        let updated_at = format!(
            "2026-{:02}-{:02}T{:02}:{:02}:00Z",
            1 + (minutes / 40_320) % 12,
            1 + (minutes / 1_440) % 28,
            (minutes / 60) % 24,
            minutes % 60
        );
        let mut doc = crate::chat_history::session_index::SessionIndexDocument {
            org_id: MEASURE_ORG.to_string(),
            session_id: session_id.clone(),
            metadata: SessionIndexMetadata {
                title: synthetic_text(&mut rng, &vocabulary, 40),
                agent: ["claude-code", "codex", "gemini"][n % 3].to_string(),
                created_at: updated_at.clone(),
                updated_at,
                ..SessionIndexMetadata::default()
            },
            ..Default::default()
        };
        for turn in 0..corpus.turns {
            let (kind, bytes) = match turn % 8 {
                0 => (IndexedTurnKind::UserMessage, small),
                1 | 5 => (IndexedTurnKind::AssistantMessage, small),
                2 => (IndexedTurnKind::Thinking, small),
                3 | 6 if rng.next().is_multiple_of(200) => {
                    (IndexedTurnKind::PullRequestCall, small)
                }
                3 | 6 => (IndexedTurnKind::ToolCall, small),
                _ => (IndexedTurnKind::ToolResult, corpus.result_bytes),
            };
            doc.entries.push(SessionIndexEntry {
                event_idx: Some(u32::try_from(turn).unwrap_or(u32::MAX)),
                kind,
                text: synthetic_text(&mut rng, &vocabulary, bytes),
                created_at: None,
            });
        }
        entries.push(SourceEntry {
            session_id,
            payload: crate::chat_history::session_index::entry_payload(&doc),
        });
    }
    entries
}

/// The source's coding-session entries, most recently updated first, read
/// through a read-only keyed pool (nothing is written to the source).
async fn read_source(config: &MeasureConfig) -> ChatHistoryResult<Vec<SourceEntry>> {
    let pool = open_read_only(
        &config.source_history,
        history_database_key(&config.master_key),
    )
    .await?;
    let limit = config.limit.map_or(i64::MAX, |limit| i64::try_from(limit).unwrap_or(i64::MAX));
    let rows = sqlx::query(
        "SELECT session_id, payload_frame FROM chat_sessions WHERE session_kind = 'coding' \
         ORDER BY updated_at DESC, session_id LIMIT ?",
    )
    .bind(limit)
    .fetch_all(&pool)
    .await?;
    let mut entries = Vec::with_capacity(rows.len());
    for row in &rows {
        let frame: Vec<u8> = row.try_get("payload_frame")?;
        entries.push(SourceEntry {
            session_id: row.try_get("session_id")?,
            payload: serde_json::from_slice(&crate::chat_history::decompress_framed(&frame)?)?,
        });
    }
    pool.close().await;
    Ok(entries)
}

async fn open_read_only(path: &Path, key: SymmetricKey) -> ChatHistoryResult<AnyPool> {
    sqlx::any::install_default_drivers();
    let url = crate::connection::sqlite_url_from_path(path)
        .map_err(|error| ChatHistoryError::DatabaseOpen(error.to_string()))?;
    let url = if url.contains('?') {
        format!("{url}&mode=ro")
    } else {
        format!("{url}?mode=ro")
    };
    let options = AnyConnectOptions::from_str(&url)
        .map_err(|error| ChatHistoryError::DatabaseOpen(error.to_string()))?;
    let options = crate::sqlcipher::keyed_any_connect_options(options);
    let key = Arc::new(key);
    AnyPoolOptions::new()
        .max_connections(1)
        .after_connect(move |conn, _meta| {
            let key = key.clone();
            Box::pin(async move { crate::sqlcipher::key_connection(conn, &key).await.map(|_| ()) })
        })
        .connect_with(options)
        .await
        .map_err(|error| ChatHistoryError::DatabaseOpen(format!("the source history: {error}")))
}

/// The entry `entry` as the index writes it.
fn prepared(entry: &SourceEntry) -> PreparedSessionIndex {
    PreparedSessionIndex {
        org_id: MEASURE_ORG.to_string(),
        session_id: entry.session_id.clone(),
        payload: entry.payload.clone(),
        sealed: None,
        tokens: Vec::new(),
        plain_tokens: Vec::new(),
        source_seq: 0,
    }
}

async fn measure_sqlite(
    config: &MeasureConfig,
    entries: &[SourceEntry],
    queries: &QuerySet,
    option: &'static str,
    features: HistoryIndexFeatures,
    full_hits: &mut BTreeMap<(&'static str, usize), BTreeSet<String>>,
) -> ChatHistoryResult<OptionReport> {
    let dir = config.work_dir.join(format!("sqlite-{option}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|error| ChatHistoryError::DatabaseOpen(error.to_string()))?;
    let store = Fts5HistoryStore::open(&dir.join("history.sqlite"), SymmetricKey::generate())
        .await
        .map_err(|error| ChatHistoryError::DatabaseOpen(error.to_string()))?;
    store.apply_index_features(features).await?;
    for entry in entries {
        store.put_entry(&prepared(entry)).await?;
    }
    let pool = store.pool().clone();
    let mut fts_tables = vec!["history_words"];
    if features.full_trigrams {
        fts_tables.push("history_subs");
    }
    if features.vocabulary_trigrams {
        fts_tables.push("history_vocab_subs");
    }
    // The word table under plain `unicode61`, for the tokenizer comparison
    // the spec asks for (option (a) only).
    if option == "a" {
        sqlx::query(
            "CREATE VIRTUAL TABLE measure_words_unicode61 USING fts5(title, body, parts, \
             content = '', tokenize = 'unicode61 remove_diacritics 2')",
        )
        .execute(&pool)
        .await?;
        let rows =
            sqlx::query("SELECT seg, session_id, turn_start, turn_end FROM history_segments")
                .fetch_all(&pool)
                .await?;
        let by_id: BTreeMap<&str, &ChatConversationPayload> =
            entries.iter().map(|e| (e.session_id.as_str(), &e.payload)).collect();
        for row in &rows {
            let session_id: String = row.try_get("session_id")?;
            let Some(payload) = by_id.get(session_id.as_str()) else {
                continue;
            };
            let range = super::segments::SegmentRange {
                start: u32::try_from(row.try_get::<i64, _>("turn_start")?).unwrap_or(0),
                end: u32::try_from(row.try_get::<i64, _>("turn_end")?).unwrap_or(0),
            };
            let text = render_segment(&payload.title, &payload.turns, range, features);
            sqlx::query(
                "INSERT INTO measure_words_unicode61 (rowid, title, body, parts) VALUES (?, ?, ?, ?)",
            )
            .bind(row.try_get::<i64, _>("seg")?)
            .bind(&text.title)
            .bind(&text.body)
            .bind(&text.parts)
            .execute(&pool)
            .await?;
        }
        fts_tables.push("measure_words_unicode61");
    }
    for table in &fts_tables {
        sqlx::query(&format!(
            "INSERT INTO {table} ({table}) VALUES ('optimize')"
        ))
        .execute(&pool)
        .await?;
    }
    sqlx::query("VACUUM").execute(&pool).await?;
    let sizes = sqlite_sizes(&pool).await?;
    let index_bytes = sizes.iter().filter(|size| size.index).map(|size| size.bytes).sum();
    let mut conn = pool.acquire().await?;
    let latencies = run_queries(
        &store,
        &mut conn,
        config.repeats,
        (config.page, config.shown),
        queries,
        option,
        full_hits,
    )
    .await?;
    drop(conn);
    pool.close().await;
    Ok(OptionReport {
        backend: "sqlite",
        option,
        features: features.to_canonical(),
        sessions: entries.len(),
        sizes,
        index_bytes,
        latencies,
    })
}

/// Bytes per table and index of a SQLite store (`dbstat`, folded by the
/// FTS5 table a shadow table belongs to). The segment index's own objects
/// are the option's index; `measure_words_unicode61` is reported apart.
async fn sqlite_sizes(pool: &AnyPool) -> ChatHistoryResult<Vec<Size>> {
    let rows = sqlx::query("SELECT name, SUM(pgsize) AS bytes FROM dbstat GROUP BY name")
        .fetch_all(pool)
        .await
        .map_err(|error| {
            ChatHistoryError::DatabaseOpen(format!(
                "this SQLite build has no dbstat table ({error}); sizes cannot be measured"
            ))
        })?;
    let mut folded: BTreeMap<String, u64> = BTreeMap::new();
    for row in &rows {
        let name: String = row.try_get("name")?;
        let bytes: i64 = row.try_get("bytes")?;
        let base = ["_data", "_idx", "_docsize", "_config", "_content"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .filter(|base| base.starts_with("history_") || base.starts_with("measure_"))
            .unwrap_or(&name)
            .to_string();
        *folded.entry(base).or_default() += u64::try_from(bytes).unwrap_or(0);
    }
    Ok(folded
        .into_iter()
        .map(|(name, bytes)| Size {
            index: name.starts_with("history_segments")
                || name.starts_with("idx_history_segments")
                || matches!(
                    name.as_str(),
                    "history_words" | "history_subs" | "history_vocab" | "history_vocab_subs"
                )
                || name.starts_with("sqlite_autoindex_history_"),
            name,
            bytes,
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn measure_postgres(
    db: &crate::Database,
    config: &MeasureConfig,
    entries: &[SourceEntry],
    queries: &QuerySet,
    option: &'static str,
    features: HistoryIndexFeatures,
    full_hits: &mut BTreeMap<(&'static str, usize), BTreeSet<String>>,
) -> ChatHistoryResult<OptionReport> {
    let pool = db.pool();
    for statement in [
        "DELETE FROM conversations WHERE org_id = $1",
        "DELETE FROM history_index_words WHERE org_id = $1",
    ] {
        sqlx::query(statement).bind(MEASURE_ORG).execute(pool).await?;
    }
    let mut conn = pool.acquire().await?;
    for entry in entries {
        let payload = &entry.payload;
        write_entry(
            &mut conn,
            features,
            MEASURE_ORG,
            &entry.session_id,
            &payload.extra_metadata.get("agent").cloned().unwrap_or_default(),
            payload,
            0,
            None,
        )
        .await?;
    }
    for statement in [
        "REINDEX TABLE conversations",
        "REINDEX TABLE history_index_words",
        "VACUUM ANALYZE conversations",
        "VACUUM ANALYZE history_index_words",
        // The segment rows' statistics, which the planner of the bounded
        // candidate lookup reads (`pg_session_index::recent_candidates`), as
        // autovacuum keeps them on a server.
        "VACUUM ANALYZE history_index_segments",
    ] {
        sqlx::query(statement).execute(&mut *conn).await?;
    }
    let sizes = postgres_sizes(&mut conn, features).await?;
    let index_bytes = sizes.iter().filter(|size| size.index).map(|size| size.bytes).sum();
    let index = PgSessionIndex::with_features(features);
    let latencies = run_queries(
        &index,
        &mut conn,
        config.repeats,
        (config.page, config.shown),
        queries,
        option,
        full_hits,
    )
    .await?;
    Ok(OptionReport {
        backend: "postgres",
        option,
        features: features.to_canonical(),
        sessions: entries.len(),
        sizes,
        index_bytes,
        latencies,
    })
}

/// Bytes of the content store's relations, indexes and index columns. The
/// option's index is what its features use: the stemmed word vector and its
/// GIN index always, the trigram indexes with `full-trigrams`, the parts
/// vector with `identifier-parts`, the vocabulary with
/// `vocabulary-trigrams`, and the segment rows (`history_index_segments`,
/// with their vectors and indexes), which serve and rank every search since
/// migration `20261126001000_history_index_segments`.
async fn postgres_sizes(
    conn: &mut sqlx::AnyConnection,
    features: HistoryIndexFeatures,
) -> ChatHistoryResult<Vec<Size>> {
    let mut sizes = Vec::new();
    for relation in [
        "conversations",
        "history_index_words",
        "history_index_segments",
    ] {
        let row = sqlx::query(&format!(
            "SELECT pg_total_relation_size('{relation}')::bigint AS bytes"
        ))
        .fetch_one(&mut *conn)
        .await?;
        sizes.push(Size {
            name: format!("{relation} (total)"),
            bytes: u64::try_from(row.try_get::<i64, _>("bytes")?).unwrap_or(0),
            index: relation == "history_index_segments"
                || (relation == "history_index_words" && features.vocabulary_trigrams),
        });
    }
    // The indexes of both relations; the session index is the segment rows'
    // (the conversation's own vectors and trigram indexes serve the
    // conversation model's search, and are reported apart).
    let rows = sqlx::query(
        "SELECT indexrelid::regclass::text AS name, pg_relation_size(indexrelid)::bigint AS bytes \
         FROM pg_index WHERE indrelid IN ('conversations'::regclass, \
                                         'history_index_segments'::regclass) ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in &rows {
        let name: String = row.try_get("name")?;
        sizes.push(Size {
            name,
            bytes: u64::try_from(row.try_get::<i64, _>("bytes")?).unwrap_or(0),
            // Already counted in the relation's total.
            index: false,
        });
    }
    for column in [
        "body",
        "payload",
        "record",
        "search_vector",
        "words_vector",
        "parts_vector",
    ] {
        let row = sqlx::query(&format!(
            "SELECT COALESCE(SUM(pg_column_size({column})), 0)::bigint AS bytes FROM conversations \
             WHERE org_id = $1"
        ))
        .bind(MEASURE_ORG)
        .fetch_one(&mut *conn)
        .await?;
        sizes.push(Size {
            name: format!("conversations.{column}"),
            bytes: u64::try_from(row.try_get::<i64, _>("bytes")?).unwrap_or(0),
            // Counted in the relation's total.
            index: false,
        });
    }
    Ok(sizes)
}

/// Run every query `repeats` times on `index`, ranking `page` hits and
/// reading the details of the first `shown`, timing each run; then rank it
/// once untimed for every hit.
#[allow(clippy::too_many_arguments)]
async fn run_queries(
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    repeats: usize,
    (page, shown): (usize, usize),
    queries: &QuerySet,
    option: &'static str,
    full_hits: &mut BTreeMap<(&'static str, usize), BTreeSet<String>>,
) -> ChatHistoryResult<Vec<ClassLatency>> {
    let mut out = Vec::new();
    for (class, list) in queries {
        let mut times = Vec::new();
        let mut answered = 0;
        let mut fewer = 0;
        let mut unserved = 0;
        let mut suggested = 0;
        for (n, text) in list.iter().enumerate() {
            let timed = SessionIndexQuery {
                query: text.clone(),
                agent: None,
                limit: page.max(1),
            };
            for _ in 0..repeats.max(1) {
                // As the REST route searches: rank, then read the details of
                // the hits it returns.
                let started = Instant::now();
                let mut ranked = index.rank_session_index(conn, MEASURE_ORG, &timed).await?;
                ranked.hits.truncate(shown);
                index.session_index_hit_details(conn, MEASURE_ORG, &timed, ranked.hits).await?;
                times.push(started.elapsed());
            }
            let every = SessionIndexQuery {
                limit: EVERY_HIT,
                ..timed
            };
            let found = index.rank_session_index(conn, MEASURE_ORG, &every).await?;
            let ids: BTreeSet<String> =
                found.hits.iter().map(|hit| hit.session_id.clone()).collect();
            if !ids.is_empty() {
                answered += 1;
            }
            if !found.unserved.is_empty() {
                unserved += 1;
            }
            if !found.suggestions.is_empty() {
                suggested += 1;
            }
            if option == "b" {
                full_hits.insert((*class, n), ids);
            } else if full_hits
                .get(&(*class, n))
                .is_some_and(|full| full.difference(&ids).next().is_some())
            {
                fewer += 1;
            }
        }
        times.sort();
        let at = |q: f64| {
            times
                .get(((times.len() as f64 - 1.0) * q).round() as usize)
                .copied()
                .unwrap_or_default()
        };
        out.push(ClassLatency {
            class,
            queries: list.len(),
            p50: at(0.5),
            p95: at(0.95),
            max: times.last().copied().unwrap_or_default(),
            answered,
            fewer_than_full: fewer,
            reported_unserved: unserved,
            with_suggestions: suggested,
        });
    }
    Ok(out)
}

/// The fixed query set, drawn deterministically from the entries' text
/// (event turns only): every [`QUERIES_PER_CLASS`]-th candidate of each
/// class, spread over the corpus.
fn query_set(entries: &[SourceEntry]) -> QuerySet {
    let mut words: BTreeMap<String, usize> = BTreeMap::new();
    let mut phrases: BTreeSet<String> = BTreeSet::new();
    let mut identifiers: BTreeSet<String> = BTreeSet::new();
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for entry in entries {
        for turn in entry.payload.turns.iter().skip(super::segments::HEADER_TURNS) {
            let tokens: Vec<&str> = turn.content.split_whitespace().collect();
            for pair in tokens.windows(2) {
                if pair.iter().all(|t| t.len() >= 4 && t.chars().all(char::is_alphabetic)) {
                    phrases.insert(format!("{} {}", pair[0], pair[1]).to_lowercase());
                }
            }
            for token in tokens {
                let token = token.trim_matches(|c: char| !c.is_alphanumeric());
                if token.len() >= 6 && token.len() <= 14 && token.chars().all(char::is_alphabetic) {
                    *words.entry(token.to_lowercase()).or_default() += 1;
                }
                if token.contains('/') && token.len() >= 8 && token.len() <= 80 {
                    paths.insert(token.to_string());
                }
                let parts = super::identifiers::identifier_parts(token);
                if parts.len() >= 2 && parts.iter().all(|p| p.len() >= 3) && !token.contains('/') {
                    identifiers.insert(token.to_string());
                }
            }
        }
    }
    let mut by_frequency: Vec<(usize, String)> =
        words.into_iter().map(|(word, count)| (count, word)).collect();
    by_frequency.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let words: Vec<String> = by_frequency.into_iter().map(|(_, word)| word).collect();
    let spread = |items: Vec<String>| -> Vec<String> {
        if items.len() <= QUERIES_PER_CLASS {
            return items;
        }
        let step = items.len() / QUERIES_PER_CLASS;
        items.into_iter().step_by(step.max(1)).take(QUERIES_PER_CLASS).collect()
    };
    let chosen_words = spread(words.clone());
    let prefixes = chosen_words.iter().map(|w| w.chars().take(4).collect()).collect();
    let typos = chosen_words
        .iter()
        .map(|w| {
            let mut chars: Vec<char> = w.chars().collect();
            let middle = chars.len() / 2;
            chars.swap(middle - 1, middle);
            chars.into_iter().collect()
        })
        .collect();
    let identifiers = spread(identifiers.into_iter().collect());
    let parts = identifiers
        .iter()
        .filter_map(|id| super::identifiers::identifier_parts(id).last().cloned())
        .collect();
    // Three substrings of each identifier (the straddle across its first
    // part boundary, a fragment from inside its longest part, and that part
    // whole), each put in the class [`classify_identifier_substring`] finds
    // for it rather than the one it was cut for.
    let mut whole_part_substrings = Vec::new();
    let mut mid_word_substrings = Vec::new();
    for id in &identifiers {
        let cut = [
            straddle(id, |c| !c.is_alphanumeric() || c.is_uppercase()),
            inner_fragment(id),
            longest_part(id),
        ];
        for query in cut.into_iter().flatten() {
            match classify_identifier_substring(id, &query) {
                IdentifierSubstringClass::WholePart => whole_part_substrings.push(query),
                IdentifierSubstringClass::MidWord => mid_word_substrings.push(query),
            }
        }
    }
    let path_substrings = spread(paths.into_iter().collect())
        .iter()
        .filter_map(|path| straddle(path, |c| c == '/'))
        .collect();
    vec![
        ("words", chosen_words),
        ("phrases", spread(phrases.into_iter().collect())),
        ("prefixes", prefixes),
        ("identifier-parts", parts),
        (
            IdentifierSubstringClass::WholePart.name(),
            spread(whole_part_substrings),
        ),
        (
            IdentifierSubstringClass::MidWord.name(),
            spread(mid_word_substrings),
        ),
        ("path-substrings", path_substrings),
        ("typos", typos),
    ]
}

/// A substring of `text` of up to seven characters that straddles the first
/// boundary `is_boundary` finds after the first character (`ion_arc` of
/// `session_archive`).
fn straddle(text: &str, is_boundary: impl Fn(char) -> bool) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let at = chars.iter().enumerate().skip(2).find(|(_, c)| is_boundary(**c))?.0;
    let start = at.saturating_sub(3);
    let end = (at + 4).min(chars.len());
    (end - start >= 5).then(|| chars[start..end].iter().collect())
}

/// What an identifier-substring query is, relative to the identifier it was
/// cut from (FSA13's re-run breakdown, operator direction 2026-11-26): which
/// index features can answer it depends on this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentifierSubstringClass {
    /// One or more whole consecutive identifier parts (`archive` or
    /// `session_archive` in `my_session_archive`): `identifier-parts` can
    /// answer it as well as the trigram tables.
    WholePart,
    /// A fragment that starts or ends inside a part (`chiv`, `ion_arc`):
    /// only a trigram table (or the vocabulary, inside one word) can answer
    /// it.
    MidWord,
}

impl IdentifierSubstringClass {
    /// The query-class name the report prints.
    pub const fn name(self) -> &'static str {
        match self {
            Self::WholePart => "id-substring:whole-part",
            Self::MidWord => "id-substring:mid-word",
        }
    }
}

/// The class of `query`, a substring of `identifier`: whole parts when its
/// own identifier parts ([`super::identifiers::identifier_parts`]) are a
/// contiguous run of the identifier's, a mid-word fragment otherwise.
pub fn classify_identifier_substring(identifier: &str, query: &str) -> IdentifierSubstringClass {
    let parts = super::identifiers::identifier_parts(identifier);
    let wanted = super::identifiers::identifier_parts(query);
    if !wanted.is_empty() && parts.windows(wanted.len()).any(|window| window == wanted.as_slice()) {
        IdentifierSubstringClass::WholePart
    } else {
        IdentifierSubstringClass::MidWord
    }
}

/// The longest part of `identifier` with at least six characters, as it is
/// spelled there (case kept).
fn longest_part(identifier: &str) -> Option<String> {
    let part = super::identifiers::identifier_parts(identifier)
        .into_iter()
        .filter(|part| part.chars().count() >= 6)
        .max_by_key(|part| part.chars().count())?;
    let lower = identifier.to_lowercase();
    // Lowercasing can change byte lengths outside ASCII; fall back to the
    // lowercased part then.
    let spelled = lower
        .find(&part)
        .filter(|_| lower.len() == identifier.len())
        .and_then(|at| identifier.get(at..at + part.len()));
    Some(spelled.map_or(part.clone(), str::to_string))
}

/// Four characters from inside the longest part of `identifier` (neither
/// its first nor its last character): `chiv` of `session_archive`.
fn inner_fragment(identifier: &str) -> Option<String> {
    let part = longest_part(identifier)?;
    let chars: Vec<char> = part.chars().collect();
    let end = (1 + 4).min(chars.len() - 1);
    (end > 3).then(|| chars[1..end].iter().collect())
}

/// The report: numbers and class names only.
pub fn render(reports: &[OptionReport], fleet_sessions: Option<u64>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for report in reports {
        let per_session = report.index_bytes / (report.sessions.max(1) as u64);
        let _ = writeln!(
            out,
            "== {} option ({}) features={} sessions={} index_bytes={} index_bytes_per_session={}{}",
            report.backend,
            report.option,
            report.features,
            report.sessions,
            report.index_bytes,
            per_session,
            fleet_sessions.map_or(String::new(), |fleet| format!(
                " fleet_estimate_bytes={}",
                per_session.saturating_mul(fleet)
            )),
        );
        for size in &report.sizes {
            let _ = writeln!(
                out,
                "   size {:<44} {:>14} bytes{}",
                size.name,
                size.bytes,
                if size.index { "  [index]" } else { "" }
            );
        }
        for class in &report.latencies {
            let _ = writeln!(
                out,
                "   latency {:<22} queries={:>3} p50_us={:>8} p95_us={:>8} max_us={:>8} \
                 answered={:>3} fewer_than_b={:>3} unserved={:>3} suggested={:>3}",
                class.class,
                class.queries,
                class.p50.as_micros(),
                class.p95.as_micros(),
                class.max.as_micros(),
                class.answered,
                class.fewer_than_full,
                class.reported_unserved,
                class.with_suggestions,
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_straddling_substring_crosses_the_boundary() {
        assert_eq!(
            straddle("session_archive", |c| c == '_').as_deref(),
            Some("ion_arc")
        );
        assert_eq!(
            straddle("SessionArchive", |c| c.is_uppercase()).as_deref(),
            Some("ionArch")
        );
        assert_eq!(
            straddle("src/history", |c| c == '/').as_deref(),
            Some("src/his")
        );
        assert_eq!(straddle("ab", |c| c == '_'), None);
    }

    #[test]
    fn identifier_substrings_are_classified_by_their_parts() {
        use IdentifierSubstringClass::{MidWord, WholePart};
        for (identifier, query, class) in [
            ("session_archive", "archive", WholePart),
            ("my_session_archive", "session_archive", WholePart),
            ("SessionArchive", "Archive", WholePart),
            ("HTTPServer", "HTTP", WholePart),
            ("session_archive", "chiv", MidWord),
            ("session_archive", "ion_arc", MidWord),
            ("SessionArchive", "ionArch", MidWord),
            ("sessionarchive", "archive", MidWord),
            ("HTTPServer", "TTPS", MidWord),
        ] {
            assert_eq!(
                classify_identifier_substring(identifier, query),
                class,
                "{query} in {identifier}"
            );
        }
    }

    #[test]
    fn the_cut_substrings_come_from_the_longest_part() {
        assert_eq!(
            longest_part("load_SessionStore").as_deref(),
            Some("Session")
        );
        assert_eq!(inner_fragment("my_archive").as_deref(), Some("rchi"));
        assert_eq!(
            inner_fragment("my_cache_db"),
            None,
            "no part of six characters"
        );
        assert_eq!(longest_part("ab_cd"), None);
    }

    #[test]
    fn the_options_are_the_four_of_the_spec() {
        let names: Vec<&str> = options().iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
        assert_eq!(options()[1].1, HistoryIndexFeatures::default());
    }
}
