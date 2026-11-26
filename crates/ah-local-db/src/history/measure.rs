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

/// What to measure.
#[derive(Debug, Clone)]
pub struct MeasureConfig {
    /// The server's `history.sqlite` (read only).
    pub source_history: PathBuf,
    /// The history master key (the server's `chat-history.master.key`).
    pub master_key: SymmetricKey,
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
}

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
    let entries = read_source(config).await?;
    let queries = query_set(&entries);
    let mut reports = Vec::new();
    let mut full_hits: BTreeMap<(&'static str, usize), BTreeSet<String>> = BTreeMap::new();
    // Option (b) first, so the others can be compared with it.
    let mut order = options().to_vec();
    order.sort_by_key(|(name, _)| *name != "b");
    let mut sqlite_reports = Vec::new();
    for (name, features) in &order {
        sqlite_reports.push(
            measure_sqlite(config, &entries, &queries, name, *features, &mut full_hits).await?,
        );
    }
    sqlite_reports.sort_by_key(|report| report.option);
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
        reports.extend(pg_reports);
    }
    Ok(reports)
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
/// `vocabulary-trigrams`.
async fn postgres_sizes(
    conn: &mut sqlx::AnyConnection,
    features: HistoryIndexFeatures,
) -> ChatHistoryResult<Vec<Size>> {
    let mut sizes = Vec::new();
    for relation in ["conversations", "history_index_words"] {
        let row = sqlx::query(&format!(
            "SELECT pg_total_relation_size('{relation}')::bigint AS bytes"
        ))
        .fetch_one(&mut *conn)
        .await?;
        sizes.push(Size {
            name: format!("{relation} (total)"),
            bytes: u64::try_from(row.try_get::<i64, _>("bytes")?).unwrap_or(0),
            index: relation == "history_index_words" && features.vocabulary_trigrams,
        });
    }
    let rows = sqlx::query(
        "SELECT indexrelid::regclass::text AS name, pg_relation_size(indexrelid)::bigint AS bytes \
         FROM pg_index WHERE indrelid = 'conversations'::regclass ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in &rows {
        let name: String = row.try_get("name")?;
        let index = match name.as_str() {
            "idx_conversations_words_vector" => true,
            "idx_conversations_title_trgm" | "idx_conversations_body_trgm" => {
                features.full_trigrams
            }
            "idx_conversations_parts_vector" => features.identifier_parts,
            _ => false,
        };
        sizes.push(Size {
            name,
            bytes: u64::try_from(row.try_get::<i64, _>("bytes")?).unwrap_or(0),
            index,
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
            index: column == "words_vector"
                || (column == "parts_vector" && features.identifier_parts),
        });
    }
    Ok(sizes)
}

/// Run every query `repeats` times on `index`, timing each run.
async fn run_queries(
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    repeats: usize,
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
            let query = SessionIndexQuery {
                query: text.clone(),
                agent: None,
                limit: 1_000,
            };
            let mut last = None;
            for _ in 0..repeats.max(1) {
                let started = Instant::now();
                let found = index.search_session_index(conn, MEASURE_ORG, &query).await?;
                times.push(started.elapsed());
                last = Some(found);
            }
            let found = last.unwrap_or_default();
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
    let identifier_substrings = identifiers
        .iter()
        .filter_map(|id| straddle(id, |c| !c.is_alphanumeric() || c.is_uppercase()))
        .collect();
    let path_substrings = spread(paths.into_iter().collect())
        .iter()
        .filter_map(|path| straddle(path, |c| c == '/'))
        .collect();
    vec![
        ("words", chosen_words),
        ("phrases", spread(phrases.into_iter().collect())),
        ("prefixes", prefixes),
        ("identifier-parts", parts),
        ("identifier-substrings", identifier_substrings),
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
    fn the_options_are_the_four_of_the_spec() {
        let names: Vec<&str> = options().iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
        assert_eq!(options()[1].1, HistoryIndexFeatures::default());
    }
}
