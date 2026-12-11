// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLite + FTS5 backend for the Semantic Index.
//!
//! A document is stored whole in `documents` (its hash decides whether it
//! changed, and its terms feed the vocabulary) and as heading-aware chunks in
//! `chunks`, which are what keyword and vector search rank
//! ([`crate::chunking`], SI-AREQ3). `chunks_fts` is an FTS5 table whose rowid
//! is the chunk's rowid. A chunk's vector is stored with the model id and
//! dimension that produced it, and only vectors of the attached provider's
//! model are compared (SI-AREQ2). The schema version is SQLite's
//! `user_version` ([`SCHEMA_VERSION`]); an index written before chunking is
//! chunked again from the content it stores when it is opened.

use crate::chunking::{ChunkConfig, Markup, Section, chunk_document};
use crate::{
    DocType, DocumentMeta, KeywordOnly, MatchType, QueryOptions, QueryReport, RankedResult,
    RefreshReport, Result, SearchMode, SemanticIndex, SemanticIndexError, VectorCoverage,
    embedding::EmbeddingProvider,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::debug;

/// The schema this code reads and writes (`PRAGMA user_version`).
/// 0 and 1: whole documents in `docs_fts`. 2: chunks. 3: each vector's model
/// and dimension, and each document's chunking.
pub const SCHEMA_VERSION: i64 = 3;

/// Chunks embedded per provider call when vectors are brought up to date.
const EMBED_BATCH: usize = 64;

/// The weights of the keyword and vector rankings in hybrid fusion
/// (`bm25-weight` and `vector-weight` of the configuration). Equal by
/// default: with convex fusion that is the only pair measured on the
/// evaluation set of SI-AREQ5 that keeps every query class at or above the
/// keyword baseline (`specs/Semantic-Index.md`, Retrieval Evaluation).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FusionWeights {
    pub bm25: f64,
    pub vector: f64,
}

impl Default for FusionWeights {
    fn default() -> Self {
        Self {
            bm25: 0.5,
            vector: 0.5,
        }
    }
}

impl FusionWeights {
    /// Check that the weights are finite, not negative and not both zero.
    ///
    /// # Errors
    ///
    /// They are not.
    pub fn validate(&self) -> Result<()> {
        let ok = |w: f64| w.is_finite() && w >= 0.0;
        if !ok(self.bm25) || !ok(self.vector) || self.bm25 + self.vector == 0.0 {
            return Err(SemanticIndexError::Other(format!(
                "bm25-weight ({}) and vector-weight ({}) must be non-negative and not both zero",
                self.bm25, self.vector
            )));
        }
        Ok(())
    }
}

/// Embed `texts` in batches of [`EMBED_BATCH`], checking that the provider
/// answers one vector of its dimension per text.
fn embed_all(provider: &dyn EmbeddingProvider, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
    let mut vectors = Vec::with_capacity(texts.len());
    for batch in texts.chunks(EMBED_BATCH) {
        let got = provider.embed_batch(batch)?;
        if got.len() != batch.len() || got.iter().any(|v| v.len() != provider.dimension()) {
            return Err(SemanticIndexError::Other(format!(
                "{} returned {} vectors for {} texts, or a vector not of dimension {}",
                provider.model_id(),
                got.len(),
                batch.len(),
                provider.dimension()
            )));
        }
        vectors.extend(got);
    }
    Ok(vectors)
}

/// Each text's vector, or why the provider refused that text
/// ([`SemanticIndexError::EmbeddingRejected`]). A batch the provider refuses
/// is retried one text at a time, so one chunk longer than the model accepts
/// does not cost its neighbours their vectors.
///
/// # Errors
///
/// The provider failed for another reason (it is unreachable, or answered
/// wrongly): no vector would come, so nothing is retried.
fn embed_each(
    provider: &dyn EmbeddingProvider,
    texts: &[&str],
) -> Result<Vec<std::result::Result<Vec<f32>, String>>> {
    let mut outcomes = Vec::with_capacity(texts.len());
    for batch in texts.chunks(EMBED_BATCH) {
        match embed_all(provider, batch) {
            Ok(vectors) => outcomes.extend(vectors.into_iter().map(Ok)),
            Err(SemanticIndexError::EmbeddingRejected(_)) if batch.len() > 1 => {
                for text in batch {
                    match embed_all(provider, &[text]) {
                        Ok(mut vector) => outcomes.push(Ok(vector.remove(0))),
                        Err(SemanticIndexError::EmbeddingRejected(why)) => outcomes.push(Err(why)),
                        Err(e) => return Err(e),
                    }
                }
            }
            Err(SemanticIndexError::EmbeddingRejected(why)) => outcomes.push(Err(why)),
            Err(e) => return Err(e),
        }
    }
    Ok(outcomes)
}

/// How many chunks each search leg asks for per requested result. Several
/// windows of one long section, or several leg hits on one section, collapse
/// into one result, so a leg that returned only `limit` chunks could leave
/// fewer than `limit` distinct sections.
const CANDIDATES_PER_RESULT: usize = 4;

/// BM25 weights of the `chunks_fts` columns (title, headings, content, tags),
/// for `bm25()` (https://www.sqlite.org/fts5.html#the_bm25_function). A
/// section whose heading names the query terms is where they are defined:
/// without the extra weight on the heading path, a short section that only
/// cites an identifier such as `FM-AREQ22` outranks the long one that defines
/// it, because BM25 normalizes by length. Measured on the evaluation set of
/// SI-AREQ5 (`specs/Semantic-Index.md`, Query Flow).
const BM25_COLUMN_WEIGHTS: &str = "1.0, 4.0, 1.0, 1.0";

/// Compute cosine similarity between two f32 slices.
fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        0.0
    } else {
        dot / (norm_a * norm_b)
    }
}

/// Reciprocal Rank Fusion: merge two ranked result lists into a single fused list.
///
/// `k` is the RRF constant (typically 60). Higher values dampen rank
/// differences. Equal fused scores are ordered by key, so a fusion is
/// reproducible.
fn reciprocal_rank_fusion<K: Clone + Ord>(
    bm25_results: &[(K, f64)],
    vec_results: &[(K, f64)],
    k: u32,
    weights: FusionWeights,
) -> Vec<(K, f64)> {
    let mut scores: BTreeMap<K, f64> = BTreeMap::new();
    for (list, weight) in [(bm25_results, weights.bm25), (vec_results, weights.vector)] {
        for (rank, (id, _)) in list.iter().enumerate() {
            *scores.entry(id.clone()).or_default() += weight / (k as f64 + rank as f64 + 1.0);
        }
    }
    let mut results: Vec<_> = scores.into_iter().collect();
    // Stable: ties keep key order.
    results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    results
}

/// How hybrid search merges the keyword and vector rankings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FusionMethod {
    /// Reciprocal rank fusion: a chunk at rank `r` (from 0) of a leg adds
    /// `weight / (61 + r)`. Ranks only, so a keyword hit far ahead of the
    /// rest counts no more than a narrow one; on the evaluation set it buried
    /// identifiers under chunks that merely cite them. Kept for comparison.
    Rrf,
    /// A convex combination of each leg's scores, min-max normalised over
    /// the leg's candidates; a chunk absent from a leg scores 0 there. A
    /// keyword hit far ahead of the rest keeps that lead, which ranks
    /// discard (Bruch, Gai and Ingber, "An Analysis of Fusion Functions for
    /// Hybrid Retrieval", ACM TOIS 2023, <https://arxiv.org/abs/2210.11934>).
    /// The default.
    #[default]
    Convex,
}

/// The convex combination of [`FusionMethod::Convex`], best first; equal
/// scores in key order.
fn convex_fusion<K: Clone + Ord>(
    bm25_results: &[(K, f64)],
    vec_results: &[(K, f64)],
    weights: FusionWeights,
) -> Vec<(K, f64)> {
    let mut scores: BTreeMap<K, f64> = BTreeMap::new();
    for (list, weight) in [(bm25_results, weights.bm25), (vec_results, weights.vector)] {
        let max = list.iter().map(|(_, s)| *s).fold(f64::NEG_INFINITY, f64::max);
        let min = list.iter().map(|(_, s)| *s).fold(f64::INFINITY, f64::min);
        for (id, score) in list {
            // One candidate, or all equal: each is the leg's best.
            let normalised = if max > min {
                (score - min) / (max - min)
            } else {
                1.0
            };
            *scores.entry(id.clone()).or_default() += weight * normalised;
        }
    }
    let mut results: Vec<_> = scores.into_iter().collect();
    results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    results
}

/// One index's candidates for a query, before fusion.
struct Candidates {
    bm25: Vec<(i64, f64)>,
    vector: Vec<(i64, f64)>,
    /// Why vector ranking was asked for and cannot run in this index.
    keyword_only: Option<KeywordOnly>,
    vectors: Option<VectorCoverage>,
}

/// The query's vector for each model, embedded once however many indexes
/// rank by it.
#[derive(Default)]
struct QueryVectors {
    by_model: Mutex<HashMap<String, std::result::Result<Vec<f32>, String>>>,
}

impl QueryVectors {
    fn get(
        &self,
        provider: &dyn EmbeddingProvider,
        text: &str,
    ) -> std::result::Result<Vec<f32>, String> {
        let mut by_model = self.by_model.lock().unwrap();
        by_model
            .entry(provider.model_id().to_string())
            .or_insert_with(|| provider.embed(text).map_err(|e| e.to_string()))
            .clone()
    }
}

/// A query ranked over several indexes: each result, keyword-only reason
/// and vector coverage with the position of its index.
pub(crate) struct Ranking {
    pub results: Vec<(usize, RankedResult)>,
    pub keyword_only: Vec<(usize, KeywordOnly)>,
    pub vectors: Vec<(usize, VectorCoverage)>,
}

/// Serialize an f32 slice to a byte vector (little-endian).
fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// Deserialize a byte slice back to a Vec<f32> (little-endian).
fn blob_to_embedding(blob: &[u8]) -> Vec<f32> {
    blob.chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

/// The largest character boundary of `s` that is at most `index` (clamped to
/// the length of `s`). `str::floor_char_boundary` is not stable on the
/// toolchain this crate supports.
fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest character boundary of `s` that is at least `index` (clamped
/// to the length of `s`).
fn ceil_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// The `doc_type IN (...)` filter of `options`, for a query whose documents
/// table is aliased `d`; empty when there is none. The values are the fixed
/// names of [`DocType`], never caller text.
fn doc_type_filter(options: &QueryOptions) -> String {
    match &options.doc_types {
        Some(types) => {
            let names: Vec<String> = types
                .iter()
                .map(|dt| format!("'{}'", SqliteSemanticIndex::doc_type_to_str(*dt)))
                .collect();
            format!(" AND d.doc_type IN ({})", names.join(","))
        }
        None => String::new(),
    }
}

/// How [`SqliteSemanticIndex::open_read_only`] lets SQLite read a database:
/// which of the files beside it SQLite may look at. Each is `mode=ro`, and
/// none creates, writes or removes a file or plays a rollback journal back
/// (<https://www.sqlite.org/uri.html>, <https://www.sqlite.org/wal.html#readonly>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadOnlyOpen {
    /// A rollback-journal database, read under its locks, so that a
    /// writer's transaction is not seen half done. A hot journal beside it
    /// fails the read (`SQLITE_READONLY_ROLLBACK`) instead of being played
    /// back, and none is created.
    Plain,
    /// A WAL database with a `-wal` beside it (a writer is running, or one
    /// stopped without a clean close): the log's committed frames are read
    /// through the existing `-shm`, which is opened read-only and never
    /// created (`readonly_shm=1`; SQLite 3.22 and later rebuild a stale
    /// WAL index in private memory). A plain read-only open would write the
    /// `-shm`.
    ReadOnlyShm,
    /// The main file alone, with no lock and no file beside it opened
    /// (`immutable=1`): a WAL database with no `-wal` (no connection is
    /// open, so the file is the whole database; a read-only open would
    /// create the `-wal` and the `-shm`), or an empty file (beside which
    /// SQLite deletes a `-wal` even when it only reads).
    Immutable,
}

impl ReadOnlyOpen {
    /// The URI parameters of the open.
    fn uri_query(self) -> &'static str {
        match self {
            Self::Plain => "mode=ro",
            Self::ReadOnlyShm => "mode=ro&readonly_shm=1",
            Self::Immutable => "mode=ro&immutable=1",
        }
    }
}

/// SQLite-backed semantic index using FTS5 for keyword search.
pub struct SqliteSemanticIndex {
    conn: Mutex<Connection>,
    #[allow(dead_code)] // Used for future DB path references
    db_path: PathBuf,
    /// Shared, so that the indexes of a workspace load one model.
    embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    chunking: ChunkConfig,
    fusion: FusionWeights,
    fusion_method: FusionMethod,
}

impl SqliteSemanticIndex {
    /// Open or create a semantic index database at the given path.
    ///
    /// # Errors
    ///
    /// The database cannot be opened, or it was written by a newer schema
    /// than [`SCHEMA_VERSION`].
    pub async fn open(db_path: &Path) -> Result<Self> {
        Self::open_with_flags(db_path, OpenFlags::default()).await
    }

    /// [`SqliteSemanticIndex::open`], refusing a name with a symbolic link
    /// anywhere in it (`SQLITE_OPEN_NOFOLLOW`: SQLite checks each component
    /// as it makes the name absolute; <https://www.sqlite.org/c3ref/open.html>),
    /// and without URI names. For a database inside a repository's state
    /// directory ([`crate::index_db`]), where a link could lead anywhere.
    pub(crate) async fn open_no_follow(db_path: &Path) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        Self::open_with_flags(db_path, flags).await
    }

    async fn open_with_flags(db_path: &Path, flags: OpenFlags) -> Result<Self> {
        let path = db_path.to_path_buf();
        let chunking = ChunkConfig::default();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            let conn = Connection::open_with_flags(&path, flags)?;
            // journal_mode pragma always returns a result row; scope the statement
            // so it's dropped before we return conn.
            {
                let mut stmt = conn.prepare("PRAGMA journal_mode=WAL")?;
                let _ = stmt.query_row([], |_row| Ok(()));
            }
            Self::init_schema(&conn, &chunking)?;
            Ok(conn)
        })
        .await
        .map_err(|e| SemanticIndexError::Other(e.to_string()))??;
        Ok(Self::from_connection(conn, db_path))
    }

    /// Open the index at `db_path` for reading only, as `how` says, for a
    /// database whose content the caller does not trust: an index in a
    /// workspace an agent can write ([`crate::index_db::IndexDb::open_read_only`],
    /// which picks `how` from what is beside the file). The database is
    /// opened `mode=ro`, never switched to WAL and never given a table or a
    /// column, so its schema must already be [`SCHEMA_VERSION`]; no file
    /// beside it is created, written or removed, and a rollback journal is
    /// never played back. Every write through the returned index fails.
    /// `no_follow` refuses a name with a symbolic link anywhere in it
    /// (`SQLITE_OPEN_NOFOLLOW`), as [`SqliteSemanticIndex::open_no_follow`].
    ///
    /// # Errors
    ///
    /// The database cannot be opened or read, or its schema is not
    /// [`SCHEMA_VERSION`].
    pub(crate) async fn open_read_only(
        db_path: &Path,
        how: ReadOnlyOpen,
        no_follow: bool,
    ) -> Result<Self> {
        let path = db_path.to_path_buf();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            match Self::connect_read_only(&path, how, no_follow) {
                // `readonly_shm` reads the WAL only through a `-shm` file it
                // can open read-only and never creates: without one (deleted,
                // or unreadable to this user), the main file is read alone,
                // as `ah_foreign_sqlite::ForeignOpenMode::NoSideFiles` does.
                Err(SemanticIndexError::Sqlite(e))
                    if how == ReadOnlyOpen::ReadOnlyShm
                        && matches!(
                            e.sqlite_error_code(),
                            Some(rusqlite::ErrorCode::CannotOpen | rusqlite::ErrorCode::ReadOnly)
                        ) =>
                {
                    debug!(
                        path = %path.display(),
                        error = %e,
                        "the -shm of the index is unusable read-only; reading the main file alone"
                    );
                    Self::connect_read_only(&path, ReadOnlyOpen::Immutable, no_follow)
                }
                other => other,
            }
        })
        .await
        .map_err(|e| SemanticIndexError::Other(e.to_string()))??;
        Ok(Self::from_connection(conn, db_path))
    }

    /// One read-only connection to `path` (see
    /// [`SqliteSemanticIndex::open_read_only`]), checked by its first read.
    fn connect_read_only(path: &Path, how: ReadOnlyOpen, no_follow: bool) -> Result<Connection> {
        // A `file:` URI, so that `how`'s parameters apply
        // (<https://www.sqlite.org/uri.html>); `mode=ro` is the same as
        // `SQLITE_OPEN_READ_ONLY`, given as well.
        let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if no_follow {
            flags |= OpenFlags::SQLITE_OPEN_NOFOLLOW;
        }
        let mut uri = url::Url::from_file_path(path).map_err(|()| {
            SemanticIndexError::Other(format!(
                "the semantic index {} cannot be named as a file: URI",
                path.display()
            ))
        })?;
        uri.set_query(Some(how.uri_query()));
        let conn = Connection::open_with_flags(uri.as_str(), flags)?;
        // SQLite opens the database file and what is beside it at the first
        // read, not at the open: reading the schema version is that read.
        let version = Self::schema_version(&conn)?;
        if version < SCHEMA_VERSION {
            return Err(SemanticIndexError::Other(format!(
                "the semantic index {} has schema {version}, older than the {SCHEMA_VERSION} \
                 this Agent Harbor reads, and it is read here without being brought up to \
                 date; run `ah search` in its repository first",
                path.display()
            )));
        }
        Ok(conn)
    }

    /// An index on `conn` with the default chunking and fusion and no
    /// embedding provider.
    fn from_connection(conn: Connection, db_path: &Path) -> Self {
        Self {
            conn: Mutex::new(conn),
            db_path: db_path.to_path_buf(),
            embedding_provider: None,
            chunking: ChunkConfig::default(),
            fusion: FusionWeights::default(),
            fusion_method: FusionMethod::default(),
        }
    }

    /// Attach an embedding provider to enable vector search and hybrid mode.
    pub fn with_embeddings(self, provider: Box<dyn EmbeddingProvider>) -> Self {
        self.with_shared_embeddings(Arc::from(provider))
    }

    /// Attach a provider that other indexes use too, such as the one
    /// provider of the indexes of a workspace ([`crate::workspace`]): the
    /// model is loaded once.
    pub fn with_shared_embeddings(mut self, provider: Arc<dyn EmbeddingProvider>) -> Self {
        self.embedding_provider = Some(provider);
        self
    }

    /// The fusion this index was opened with.
    pub fn fusion(&self) -> (FusionWeights, FusionMethod) {
        (self.fusion, self.fusion_method)
    }

    /// Whether the index has no chunk, so a query has nothing to rank in it.
    ///
    /// # Errors
    ///
    /// The database cannot be read.
    pub fn is_empty(&self) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let any: Option<i64> = conn
            .query_row("SELECT rowid FROM chunks LIMIT 1", [], |r| r.get(0))
            .optional()?;
        Ok(any.is_none())
    }

    /// Fuse keyword and vector rankings with `weights`.
    ///
    /// # Errors
    ///
    /// `weights` are invalid ([`FusionWeights::validate`]).
    pub fn with_fusion_weights(mut self, weights: FusionWeights) -> Result<Self> {
        weights.validate()?;
        self.fusion = weights;
        Ok(self)
    }

    /// Merge the rankings of hybrid search with `method`.
    pub fn with_fusion_method(mut self, method: FusionMethod) -> Self {
        self.fusion_method = method;
        self
    }

    /// The model id of the attached provider, if any.
    pub fn embedding_model(&self) -> Option<&str> {
        self.embedding_provider.as_deref().map(EmbeddingProvider::model_id)
    }

    /// How many chunks have a vector of the attached provider's model, out
    /// of all chunks; `None` without a provider.
    ///
    /// # Errors
    ///
    /// The database cannot be read.
    pub fn vector_coverage(&self) -> Result<Option<VectorCoverage>> {
        let conn = self.conn.lock().unwrap();
        self.coverage_in(&conn)
    }

    fn coverage_in(&self, conn: &Connection) -> Result<Option<VectorCoverage>> {
        let Some(provider) = self.embedding_provider.as_deref() else {
            return Ok(None);
        };
        let (embedded, rejected, chunks, rejection): (i64, i64, i64, Option<String>) = conn
            .query_row(
                "SELECT COUNT(*) FILTER (WHERE embedding IS NOT NULL AND embedding_model = ?1
                                         AND embedding_dim = ?2),
                        COUNT(*) FILTER (WHERE embedding IS NULL AND embedding_error IS NOT NULL
                                         AND embedding_model = ?1 AND embedding_dim = ?2),
                        COUNT(*),
                        MIN(CASE WHEN embedding IS NULL AND embedding_model = ?1
                                      AND embedding_dim = ?2 THEN embedding_error END)
                 FROM chunks",
                params![provider.model_id(), provider.dimension() as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        Ok(Some(VectorCoverage {
            model: provider.model_id().to_string(),
            embedded: embedded as usize,
            chunks: chunks as usize,
            rejected: rejected as usize,
            rejection,
        }))
    }

    /// Give every chunk that has no vector of the attached provider's model
    /// one: chunks indexed without a provider or while it failed, and every
    /// chunk after the configured model changed (SI-AREQ2), and chunks the
    /// provider refused before, which are tried again. A chunk the provider
    /// refuses keeps the reason, so the coverage reports it (SI-AREQ1: no
    /// chunk is left without a vector silently). Does nothing without a
    /// provider. Each batch is stored as soon as it is embedded, so an
    /// interrupted refresh keeps its progress.
    ///
    /// # Errors
    ///
    /// The provider fails (the vectors stored before the failure stay), or
    /// the database cannot be written.
    pub fn refresh_embeddings(&self) -> Result<RefreshReport> {
        let Some(provider) = self.embedding_provider.as_deref() else {
            return Ok(RefreshReport::default());
        };
        let conn = self.conn.lock().unwrap();
        let model = provider.model_id();
        let dim = provider.dimension() as i64;
        let stale: Vec<(i64, String)> = {
            let mut stmt = conn.prepare(
                "SELECT rowid, content FROM chunks
                 WHERE embedding IS NULL OR embedding_model IS NOT ?1 OR embedding_dim IS NOT ?2
                 ORDER BY rowid",
            )?;
            let rows = stmt
                .query_map(params![model, dim], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows
        };
        let mut report = RefreshReport::default();
        for batch in stale.chunks(EMBED_BATCH) {
            let texts: Vec<&str> = batch.iter().map(|(_, text)| text.as_str()).collect();
            let outcomes = embed_each(provider, &texts)?;
            let tx = conn.unchecked_transaction()?;
            {
                let mut stmt = tx.prepare(
                    "UPDATE chunks SET embedding = ?1, embedding_model = ?2, embedding_dim = ?3,
                                       embedding_error = ?4
                     WHERE rowid = ?5",
                )?;
                for ((rowid, _), outcome) in batch.iter().zip(outcomes) {
                    match outcome {
                        Ok(vector) => {
                            stmt.execute(params![
                                embedding_to_blob(&vector),
                                model,
                                dim,
                                None::<String>,
                                rowid
                            ])?;
                            report.embedded += 1;
                        }
                        Err(why) => {
                            stmt.execute(params![None::<Vec<u8>>, model, dim, why, rowid])?;
                            report.rejected += 1;
                            report.rejection.get_or_insert(why);
                        }
                    }
                }
            }
            tx.commit()?;
        }
        debug!(
            embedded = report.embedded,
            rejected = report.rejected,
            model,
            "Refreshed embeddings"
        );
        Ok(report)
    }

    /// The ids of every indexed document, in id order.
    ///
    /// # Errors
    ///
    /// The database cannot be read.
    pub fn document_ids(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id FROM documents ORDER BY id")?;
        let ids = stmt
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<String>, _>>()?;
        Ok(ids)
    }

    /// Chunk documents indexed from now on with `config`.
    ///
    /// # Errors
    ///
    /// `config` is invalid ([`ChunkConfig::validate`]).
    pub fn with_chunking(mut self, config: ChunkConfig) -> Result<Self> {
        config.validate()?;
        self.chunking = config;
        Ok(self)
    }

    /// The database's schema version (`PRAGMA user_version`), refusing one
    /// newer than [`SCHEMA_VERSION`].
    fn schema_version(conn: &Connection) -> Result<i64> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(SemanticIndexError::Other(format!(
                "the index was written by a newer Agent Harbor (schema {version}, this one \
                 reads {SCHEMA_VERSION}); rebuild it with `ah search reindex`"
            )));
        }
        Ok(version)
    }

    fn init_schema(conn: &Connection, chunking: &ChunkConfig) -> Result<()> {
        let version = Self::schema_version(conn)?;

        // Use execute_batch for DDL statements — conn.execute() raises
        // ExecuteReturnedResults for virtual table creation in rusqlite 0.31.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS documents (
                rowid        INTEGER PRIMARY KEY,
                id           TEXT UNIQUE NOT NULL,
                source_path  TEXT NOT NULL,
                doc_type     TEXT NOT NULL,
                title        TEXT NOT NULL,
                content      TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                last_modified TEXT NOT NULL,
                tags         TEXT,
                indexed_at   TEXT NOT NULL DEFAULT (datetime('now')),
                chunking     TEXT
            );
            CREATE TABLE IF NOT EXISTS chunks (
                rowid        INTEGER PRIMARY KEY,
                doc_id       TEXT NOT NULL,
                ordinal      INTEGER NOT NULL,
                heading      TEXT,
                anchor       TEXT,
                heading_path TEXT,
                content      TEXT NOT NULL,
                embedding    BLOB,
                embedding_model TEXT,
                embedding_dim   INTEGER,
                embedding_error TEXT,
                UNIQUE (doc_id, ordinal)
            );
            CREATE INDEX IF NOT EXISTS chunks_by_doc ON chunks (doc_id);
            CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
                title, headings, content, tags,
                tokenize='porter unicode61'
            );
            CREATE TABLE IF NOT EXISTS vocabulary (
                term      TEXT PRIMARY KEY,
                frequency INTEGER NOT NULL DEFAULT 1,
                doc_count INTEGER NOT NULL DEFAULT 1
            );",
        )?;

        // Columns of schema 3 on tables an older version created.
        Self::ensure_column(conn, "documents", "chunking", "TEXT")?;
        Self::ensure_column(conn, "chunks", "embedding_model", "TEXT")?;
        Self::ensure_column(conn, "chunks", "embedding_dim", "INTEGER")?;
        Self::ensure_column(conn, "chunks", "embedding_error", "TEXT")?;
        if version < 2 {
            Self::migrate_to_chunks(conn, chunking)?;
        }
        if version < SCHEMA_VERSION {
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
        }
        Ok(())
    }

    /// Add `column` to `table` unless it is there. A vector stored before
    /// schema 3 has no model, so it is never compared, and the next
    /// [`SqliteSemanticIndex::refresh_embeddings`] replaces it.
    fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<()> {
        let present = {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            names.iter().any(|n| n == column)
        };
        if !present {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl};"))?;
        }
        Ok(())
    }

    /// Chunk every stored document that has no chunks yet (an index of schema
    /// 0 or 1, which stored whole documents), drop the old whole-document FTS
    /// table and record the schema version, in one transaction. Without
    /// this, an index built by an earlier version would open with no chunks
    /// and answer every query with nothing, silently. Vectors are not
    /// carried over: they were of whole documents.
    fn migrate_to_chunks(conn: &Connection, chunking: &ChunkConfig) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        let pending: Vec<(String, String, String, String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT id, source_path, title, content, tags FROM documents d
                 WHERE NOT EXISTS (SELECT 1 FROM chunks c WHERE c.doc_id = d.id)",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            rows
        };
        for (id, source_path, title, content, tags) in &pending {
            Self::insert_chunks(
                &tx,
                None,
                chunking,
                id,
                source_path,
                title,
                content,
                tags.as_deref().unwrap_or("[]"),
            )?;
        }
        tx.execute_batch("DROP TABLE IF EXISTS docs_fts;")?;
        tx.commit()?;
        if !pending.is_empty() {
            debug!(
                documents = pending.len(),
                "Chunked the documents of an older index"
            );
        }
        Ok(())
    }

    /// Chunk `content` and store the chunks of document `doc_id`, with a
    /// vector each when `provider` is given. The caller holds a transaction
    /// and has removed the document's previous chunks.
    #[allow(clippy::too_many_arguments)]
    fn insert_chunks(
        conn: &Connection,
        provider: Option<&dyn EmbeddingProvider>,
        chunking: &ChunkConfig,
        doc_id: &str,
        source_path: &str,
        title: &str,
        content: &str,
        tags_json: &str,
    ) -> Result<()> {
        let chunks = chunk_document(Markup::of_path(source_path), content, chunking)?;
        // One provider call per batch of chunks. A chunk the provider refuses
        // keeps the reason (`embed_each`); a provider that fails altogether
        // leaves the document without vectors (it is still found by
        // keywords), and the next `refresh_embeddings` tries again, and
        // reports what it could not do.
        type Stored = (Option<Vec<u8>>, Option<String>);
        let stored: Vec<Stored> = match provider {
            None => vec![(None, None); chunks.len()],
            Some(p) => {
                let texts: Vec<&str> = chunks.iter().map(|c| c.text.as_str()).collect();
                match embed_each(p, &texts) {
                    Ok(outcomes) => outcomes
                        .into_iter()
                        .map(|o| match o {
                            Ok(vector) => (Some(embedding_to_blob(&vector)), None),
                            Err(why) => (None, Some(why)),
                        })
                        .collect(),
                    Err(e) => {
                        tracing::warn!(id = %doc_id, error = %e, "Failed to compute embeddings, skipping");
                        vec![(None, None); chunks.len()]
                    }
                }
            }
        };
        let (model, dim) = match provider {
            Some(p) => (Some(p.model_id()), Some(p.dimension() as i64)),
            None => (None, None),
        };
        let mut insert_chunk = conn.prepare(
            "INSERT INTO chunks (doc_id, ordinal, heading, anchor, heading_path, content,
                                 embedding, embedding_model, embedding_dim, embedding_error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        let mut insert_fts = conn.prepare(
            "INSERT INTO chunks_fts (rowid, title, headings, content, tags) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (ordinal, (chunk, (embedding, error))) in chunks.iter().zip(stored).enumerate() {
            // A refused chunk records the model that refused it, so the
            // coverage of that model counts it.
            let (model, dim) = if embedding.is_some() || error.is_some() {
                (model, dim)
            } else {
                (None, None)
            };
            let section = chunk.section.as_ref();
            let heading_path =
                section.map(|s| serde_json::to_string(&s.heading_path)).transpose()?;
            insert_chunk.execute(params![
                doc_id,
                ordinal as i64,
                section.map(|s| s.heading.as_str()),
                section.map(|s| s.anchor.as_str()),
                heading_path,
                chunk.text,
                embedding,
                model,
                dim,
                error,
            ])?;
            let rowid = conn.last_insert_rowid();
            // The heading path is searchable on every window of a section,
            // not only the first, which starts with the heading line.
            let headings = section.map(|s| s.heading_path.join(" / ")).unwrap_or_default();
            insert_fts.execute(params![rowid, title, headings, chunk.text, tags_json])?;
        }
        Ok(())
    }

    /// Remove the chunks of document `doc_id` and their FTS rows.
    fn delete_chunks(conn: &Connection, doc_id: &str) -> Result<()> {
        conn.execute(
            "DELETE FROM chunks_fts WHERE rowid IN (SELECT rowid FROM chunks WHERE doc_id = ?1)",
            params![doc_id],
        )?;
        conn.execute("DELETE FROM chunks WHERE doc_id = ?1", params![doc_id])?;
        Ok(())
    }

    fn content_hash(content: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// The excerpt of `content` around the first query word it contains.
    ///
    /// Matching is case-insensitive for ASCII only: `to_ascii_lowercase`
    /// keeps every byte offset of `content`, which Unicode lowercasing does
    /// not (it can change a character's length). Every cut is moved to a
    /// character boundary, because the window is counted in bytes and specs
    /// hold multi-byte characters such as `✓` and `—`.
    fn extract_snippet(content: &str, query: &str, window: usize) -> String {
        // Find the first occurrence of any query word in the content
        let query_words: Vec<&str> = query.split_whitespace().collect();
        let content_lower = content.to_ascii_lowercase();

        for word in &query_words {
            if let Some(pos) = content_lower.find(&word.to_ascii_lowercase()) {
                let start = floor_char_boundary(content, pos.saturating_sub(window));
                let end = ceil_char_boundary(content, pos + word.len() + window);
                // Find clean boundaries (newlines or start/end)
                let snippet_start =
                    content[start..pos].rfind('\n').map(|p| start + p + 1).unwrap_or(start);
                let snippet_end = content[pos..end].find('\n').map(|p| pos + p).unwrap_or(end);
                let mut snippet = content[snippet_start..snippet_end].trim().to_string();
                if snippet_start > 0 {
                    snippet = format!("...{snippet}");
                }
                if snippet_end < content.len() {
                    snippet = format!("{snippet}...");
                }
                return snippet;
            }
        }

        // Fallback: first N characters
        let end = floor_char_boundary(content, window * 2);
        let snippet = content[..end].trim().to_string();
        if end < content.len() {
            format!("{snippet}...")
        } else {
            snippet
        }
    }

    fn doc_type_to_str(dt: DocType) -> &'static str {
        match dt {
            DocType::Spec => "spec",
            DocType::Milestone => "milestone",
            DocType::CodeDoc => "code_doc",
            DocType::DependencyDoc => "dependency_doc",
            DocType::Memory => "memory",
        }
    }

    fn str_to_doc_type(s: &str) -> DocType {
        match s {
            "spec" => DocType::Spec,
            "milestone" => DocType::Milestone,
            "code_doc" => DocType::CodeDoc,
            "dependency_doc" => DocType::DependencyDoc,
            "memory" => DocType::Memory,
            _ => DocType::Spec,
        }
    }

    /// Run BM25 keyword search via FTS5 over chunks. Returns (chunk rowid,
    /// score) pairs, best first; equal scores in rowid order.
    fn bm25_search(
        conn: &Connection,
        text: &str,
        options: &QueryOptions,
        limit: usize,
    ) -> Result<Vec<(i64, f64)>> {
        // Each word is quoted, so FTS5 query syntax in the text is literal
        // (https://www.sqlite.org/fts5.html#full_text_query_syntax), and the
        // words are alternatives (OR), ranked by BM25. Requiring every word
        // (FTS5's implicit AND) worked on whole documents, which contain
        // most words of a question; a single section rarely contains "where",
        // "can" and "I" as well as the words that matter, so it found no
        // section for most questions. BM25's inverse document frequency
        // gives such common words little weight.
        let fts_query: String = text
            .split_whitespace()
            .map(|w| w.replace('"', ""))
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        if fts_query.is_empty() {
            return Ok(vec![]);
        }
        let sql = format!(
            "SELECT c.rowid, bm25(chunks_fts, {BM25_COLUMN_WEIGHTS}) AS score
             FROM chunks_fts
             JOIN chunks c ON c.rowid = chunks_fts.rowid
             JOIN documents d ON d.id = c.doc_id
             WHERE chunks_fts MATCH ?1{}
             ORDER BY score, c.rowid LIMIT ?2",
            doc_type_filter(options),
        );
        let mut stmt = conn.prepare(&sql)?;
        let results = stmt
            .query_map(params![fts_query, limit as i64], |row| {
                // Negate: FTS5 BM25 returns negative scores
                Ok((row.get::<_, i64>(0)?, -row.get::<_, f64>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(results)
    }

    /// Run vector similarity search over chunks. Returns (chunk rowid, score)
    /// pairs sorted by cosine similarity.
    fn vector_search(
        conn: &Connection,
        provider: &dyn EmbeddingProvider,
        query_embedding: &[f32],
        options: &QueryOptions,
        limit: usize,
    ) -> Result<Vec<(i64, f64)>> {
        // Only vectors of the provider's model and dimension: a vector of
        // another model is in another space, and its cosine means nothing.
        let sql = format!(
            "SELECT c.rowid, c.embedding FROM chunks c JOIN documents d ON d.id = c.doc_id
             WHERE c.embedding IS NOT NULL AND c.embedding_model = ?1 AND c.embedding_dim = ?2{}",
            doc_type_filter(options)
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut scored: Vec<(i64, f64)> = stmt
            .query_map(
                params![provider.model_id(), provider.dimension() as i64],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )?
            .filter_map(|r| r.ok())
            .map(|(id, blob)| {
                let sim = cosine_similarity(query_embedding, &blob_to_embedding(&blob)) as f64;
                (id, sim)
            })
            .collect();

        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0))
        });
        scored.truncate(limit);
        Ok(scored)
    }

    /// This index's candidates for `text` (Query Flow, steps 1 and 2): its
    /// best `per_leg` chunks by keywords, and by vectors when they were asked
    /// for and can be ranked here, or else the reason they cannot.
    fn candidates(
        &self,
        text: &str,
        options: &QueryOptions,
        per_leg: usize,
        query_vectors: &QueryVectors,
    ) -> Result<Candidates> {
        let conn = self.conn.lock().unwrap();
        let vectors = self.coverage_in(&conn)?;
        let mut keyword_only = None;
        let mut vector = vec![];
        if options.mode != SearchMode::Keyword {
            match (self.embedding_provider.as_deref(), &vectors) {
                (None, _) => keyword_only = Some(KeywordOnly::NoProvider),
                (Some(provider), Some(coverage)) if coverage.embedded == 0 => {
                    keyword_only = Some(KeywordOnly::NoVectors {
                        model: provider.model_id().to_string(),
                    });
                }
                (Some(provider), _) => match query_vectors.get(provider, text) {
                    Ok(query) => {
                        vector = Self::vector_search(&conn, provider, &query, options, per_leg)?;
                    }
                    Err(error) => keyword_only = Some(KeywordOnly::ProviderFailed { error }),
                },
            }
        }
        // Always: when vectors cannot rank in one index, every index of the
        // query ranks by keywords.
        let bm25 = Self::bm25_search(&conn, text, options, per_leg)?;
        Ok(Candidates {
            bm25,
            vector,
            keyword_only,
            vectors,
        })
    }

    /// Rank `text` over `indexes` as one corpus (Query Flow; Workspace
    /// Search in `specs/Semantic-Index.md`): the candidates of every index
    /// are fused as one list, so each leg's scores are normalised over all
    /// of them and the results are the best sections whatever their index.
    /// Vectors rank only when they can in every index; otherwise every index
    /// ranks by keywords and each that could not says why (SI-AREQ1). A
    /// single index is the case of one.
    pub(crate) fn rank_many(
        indexes: &[&SqliteSemanticIndex],
        text: &str,
        options: &QueryOptions,
        weights: FusionWeights,
        method: FusionMethod,
    ) -> Result<Ranking> {
        let limit = options.limit.unwrap_or(10);
        let per_leg = limit.saturating_mul(CANDIDATES_PER_RESULT);
        let query_vectors = QueryVectors::default();
        let mut bm25 = vec![];
        let mut vector = vec![];
        let mut keyword_only = vec![];
        let mut vectors = vec![];
        for (i, index) in indexes.iter().enumerate() {
            let candidates = index.candidates(text, options, per_leg, &query_vectors)?;
            bm25.extend(candidates.bm25.into_iter().map(|(row, score)| ((i, row), score)));
            vector.extend(candidates.vector.into_iter().map(|(row, score)| ((i, row), score)));
            if let Some(reason) = candidates.keyword_only {
                debug!(%reason, index = i, "Ranking by keywords only");
                keyword_only.push((i, reason));
            }
            if let Some(coverage) = candidates.vectors {
                vectors.push((i, coverage));
            }
        }
        let mode = if keyword_only.is_empty() {
            options.mode
        } else {
            SearchMode::Keyword
        };

        // Best first; equal scores in key order, which within one index is
        // the order of its own legs.
        let best_first = |a: &((usize, i64), f64), b: &((usize, i64), f64)| {
            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0))
        };
        bm25.sort_by(best_first);
        vector.sort_by(best_first);
        let (fused, match_type) = match mode {
            SearchMode::Keyword => (bm25, MatchType::Keyword),
            SearchMode::Semantic => (vector, MatchType::Semantic),
            SearchMode::Hybrid => (
                match method {
                    FusionMethod::Rrf => reciprocal_rank_fusion(&bm25, &vector, 60, weights),
                    FusionMethod::Convex => convex_fusion(&bm25, &vector, weights),
                },
                MatchType::Hybrid,
            ),
        };

        // Each index turns its chunks into sections; the sections are then
        // put back in the order of the fused list.
        let scale = fused.iter().map(|(_, score)| *score).reduce(f64::max).unwrap_or(1.0);
        let position: HashMap<(usize, i64), usize> =
            fused.iter().enumerate().map(|(pos, (key, _))| (*key, pos)).collect();
        let mut results = vec![];
        for (i, index) in indexes.iter().enumerate() {
            let own: Vec<(i64, f64)> = fused
                .iter()
                .filter(|((j, _), _)| *j == i)
                .map(|((_, row), score)| (*row, *score))
                .collect();
            if own.is_empty() {
                continue;
            }
            let conn = index.conn.lock().unwrap();
            for (row, result) in
                Self::build_ranked_results(&conn, &own, text, match_type, limit, scale)?
            {
                results.push((position[&(i, row)], i, result));
            }
        }
        results.sort_by_key(|(pos, _, _)| *pos);
        results.truncate(limit);
        if let Some(min_score) = options.min_score {
            results.retain(|(_, _, r)| r.score >= min_score);
        }
        Ok(Ranking {
            results: results.into_iter().map(|(_, i, result)| (i, result)).collect(),
            keyword_only,
            vectors,
        })
    }

    /// Build `RankedResult`s from ranked (chunk rowid, score) pairs: one per
    /// section, at the rank of its best chunk, at most `limit`, each with
    /// that chunk. Scores are divided by `scale`, the best fused score of the
    /// query, so they run from 0.0 to 1.0 across every index it ranked.
    fn build_ranked_results(
        conn: &Connection,
        id_scores: &[(i64, f64)],
        query_text: &str,
        match_type: MatchType,
        limit: usize,
        scale: f64,
    ) -> Result<Vec<(i64, RankedResult)>> {
        let mut stmt = conn.prepare(
            "SELECT d.id, d.source_path, d.doc_type, d.title, d.last_modified, d.tags,
                    c.heading, c.anchor, c.heading_path, c.content
             FROM chunks c JOIN documents d ON d.id = c.doc_id WHERE c.rowid = ?1",
        )?;
        let mut seen: HashSet<(String, Option<String>)> = HashSet::new();
        let mut results = Vec::with_capacity(limit);
        for (rowid, score) in id_scores {
            if results.len() == limit {
                break;
            }
            type Row = (
                String,
                String,
                String,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                String,
            );
            let row: Option<Row> = stmt
                .query_row(params![rowid], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                })
                .optional()?;
            let Some((
                id,
                source_path,
                doc_type,
                title,
                last_modified,
                tags,
                heading,
                anchor,
                path,
                content,
            )) = row
            else {
                continue;
            };
            if !seen.insert((id.clone(), anchor.clone())) {
                continue; // another window of a section already listed
            }
            let section = match (heading, anchor, path) {
                (Some(heading), Some(anchor), Some(path)) => Some(Section {
                    heading,
                    anchor,
                    heading_path: serde_json::from_str(&path)?,
                }),
                _ => None,
            };
            results.push((
                *rowid,
                RankedResult {
                    document: DocumentMeta {
                        id,
                        source_path,
                        doc_type: Self::str_to_doc_type(&doc_type),
                        title,
                        last_modified,
                        tags: tags.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
                    },
                    score: if scale > 0.0 { score / scale } else { *score },
                    snippet: Self::extract_snippet(&content, query_text, 150),
                    match_type,
                    section,
                },
            ));
        }
        Ok(results)
    }

    fn update_vocabulary(conn: &Connection, content: &str) -> Result<()> {
        // Extract unique terms (simple word tokenization)
        let mut terms: HashMap<String, usize> = HashMap::new();
        for word in content.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_') {
            let word = word.trim();
            if word.len() >= 3 {
                *terms.entry(word.to_string()).or_default() += 1;
            }
        }

        let mut stmt = conn.prepare(
            "INSERT INTO vocabulary (term, frequency, doc_count)
             VALUES (?1, ?2, 1)
             ON CONFLICT(term) DO UPDATE SET
                frequency = frequency + ?2,
                doc_count = doc_count + 1",
        )?;

        for (term, freq) in &terms {
            stmt.execute(params![term, freq])?;
        }

        Ok(())
    }
}

impl SemanticIndex for SqliteSemanticIndex {
    async fn index_document(&self, meta: &DocumentMeta, content: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let hash = Self::content_hash(content);
        let doc_type = Self::doc_type_to_str(meta.doc_type);
        let tags_json = serde_json::to_string(&meta.tags)?;

        // One transaction per document. Without it every statement commits on
        // its own, and each of the document's vocabulary upserts (thousands
        // for a long spec) costs a WAL sync: indexing this repository's specs
        // wrote 41 GB for a 48 MB index and ran for over half an hour. It
        // also makes the document land completely or not at all: a failure
        // part-way leaves no stored document without its chunks or
        // vocabulary rows.
        let tx = conn.unchecked_transaction()?;
        Self::delete_chunks(&tx, &meta.id)?;
        tx.execute(
            "INSERT OR REPLACE INTO documents (id, source_path, doc_type, title, content, content_hash, last_modified, tags, chunking)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                meta.id,
                meta.source_path,
                doc_type,
                meta.title,
                content,
                hash,
                meta.last_modified,
                tags_json,
                serde_json::to_string(&self.chunking)?,
            ],
        )?;
        Self::insert_chunks(
            &tx,
            self.embedding_provider.as_deref(),
            &self.chunking,
            &meta.id,
            &meta.source_path,
            &meta.title,
            content,
            &tags_json,
        )?;
        Self::update_vocabulary(&tx, content)?;
        tx.commit()?;

        debug!(id = %meta.id, "Indexed document");
        Ok(())
    }

    async fn query(&self, text: &str, options: &QueryOptions) -> Result<Vec<RankedResult>> {
        Ok(self.query_with_report(text, options).await?.results)
    }

    fn has_embedding_provider(&self) -> bool {
        self.embedding_provider.is_some()
    }

    async fn query_with_report(&self, text: &str, options: &QueryOptions) -> Result<QueryReport> {
        let (weights, method) = self.fusion();
        let ranking = Self::rank_many(&[self], text, options, weights, method)?;
        Ok(QueryReport {
            results: ranking.results.into_iter().map(|(_, result)| result).collect(),
            keyword_only: ranking.keyword_only.into_iter().next().map(|(_, reason)| reason),
            vectors: ranking.vectors.into_iter().next().map(|(_, coverage)| coverage),
        })
    }

    async fn remove(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        Self::delete_chunks(&tx, id)?;
        tx.execute("DELETE FROM documents WHERE id = ?1", params![id])?;
        tx.commit()?;
        debug!(id = %id, "Removed document");
        Ok(())
    }

    async fn update(&self, meta: &DocumentMeta, content: &str) -> Result<bool> {
        let new_hash = Self::content_hash(content);

        // Unchanged only when the content and the chunking it was cut with
        // are both the same; vectors of another model are the business of
        // `refresh_embeddings`, which keeps the chunks.
        let chunking = serde_json::to_string(&self.chunking)?;
        let existing: Option<(String, Option<String>)> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT content_hash, chunking FROM documents WHERE id = ?1",
                params![meta.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
        };

        if existing == Some((new_hash, Some(chunking))) {
            return Ok(false); // Content and chunking unchanged
        }

        self.index_document(meta, content).await?;
        Ok(true)
    }

    async fn vocabulary(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();

        let mut stmt = conn.prepare(
            "SELECT term FROM vocabulary ORDER BY doc_count DESC, frequency DESC LIMIT 10000",
        )?;

        let terms: Vec<String> =
            stmt.query_map([], |row| row.get(0))?.filter_map(|r| r.ok()).collect();

        Ok(terms)
    }

    async fn document_count(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: usize =
            conn.query_row("SELECT COUNT(*) FROM documents", [], |row| row.get(0))?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    async fn create_test_index() -> (SqliteSemanticIndex, NamedTempFile) {
        let tmp = NamedTempFile::new().unwrap();
        let idx = SqliteSemanticIndex::open(tmp.path()).await.unwrap();
        (idx, tmp)
    }

    fn sample_meta(id: &str, title: &str, doc_type: DocType) -> DocumentMeta {
        DocumentMeta {
            id: id.to_string(),
            source_path: format!("specs/{id}"),
            doc_type,
            title: title.to_string(),
            last_modified: "2026-04-05T00:00:00Z".to_string(),
            tags: vec![],
        }
    }

    #[tokio::test]
    async fn test_semantic_index_bm25_search() {
        let (idx, _tmp) = create_test_index().await;

        // Index sample documents
        idx.index_document(
            &sample_meta("acp.md", "ACP Protocol", DocType::Spec),
            "The Agent Client Protocol (ACP) defines how agents communicate with the server via JSON-RPC over Unix sockets or WebSocket connections.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("sandbox.md", "Sandbox Isolation", DocType::Spec),
            "Agent Harbor provides sandbox isolation using Linux namespaces, seccomp filters, and filesystem overlays to contain agent operations.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("agentharborfs.md", "AgentHarborFS", DocType::Spec),
            "AgentHarborFS is a FUSE-based filesystem that provides transparent file access interception for agents, enabling copy-on-write snapshots and audit logging.",
        ).await.unwrap();

        // Search for sandbox-related content
        let results = idx.query("sandbox isolation", &QueryOptions::default()).await.unwrap();

        assert!(
            !results.is_empty(),
            "Should find results for 'sandbox isolation'"
        );
        assert_eq!(
            results[0].document.id, "sandbox.md",
            "Top result should be the sandbox doc"
        );
    }

    #[tokio::test]
    async fn test_semantic_index_incremental_update() {
        let (idx, _tmp) = create_test_index().await;
        let meta = sample_meta("test.md", "Test Doc", DocType::Spec);

        // Index initial content
        idx.index_document(&meta, "Original content about testing").await.unwrap();

        // Update with same content — should return false (no change)
        let changed = idx.update(&meta, "Original content about testing").await.unwrap();
        assert!(!changed, "Should not re-index unchanged content");

        // Update with new content — should return true
        let changed =
            idx.update(&meta, "Updated content about testing improvements").await.unwrap();
        assert!(changed, "Should re-index changed content");
    }

    #[tokio::test]
    async fn test_semantic_index_vocabulary() {
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("test.md", "Test", DocType::Spec),
            "AgentHarborFS provides FUSE-based filesystem access. ACP uses JSON-RPC. sqlite-vec enables vector search.",
        ).await.unwrap();

        let vocab = idx.vocabulary().await.unwrap();
        assert!(
            vocab.contains(&"AgentHarborFS".to_string()),
            "Vocabulary should contain 'AgentHarborFS'"
        );
        assert!(
            vocab.contains(&"ACP".to_string()),
            "Vocabulary should contain 'ACP'"
        );
        assert!(
            vocab.contains(&"sqlite-vec".to_string()),
            "Vocabulary should contain 'sqlite-vec'"
        );
    }

    #[tokio::test]
    async fn test_semantic_index_doc_type_filter() {
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("spec.md", "A Spec", DocType::Spec),
            "This is a specification document about features.",
        )
        .await
        .unwrap();

        idx.index_document(
            &sample_meta("memory.md", "A Memory", DocType::Memory),
            "This is a memory document about features.",
        )
        .await
        .unwrap();

        // Search with spec filter
        let results = idx
            .query(
                "features",
                &QueryOptions {
                    doc_types: Some(vec![DocType::Spec]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].document.doc_type, DocType::Spec);
    }

    #[tokio::test]
    async fn test_semantic_index_remove() {
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("removeme.md", "Remove Me", DocType::Spec),
            "Content to be removed",
        )
        .await
        .unwrap();

        assert_eq!(idx.document_count().await.unwrap(), 1);
        idx.remove("removeme.md").await.unwrap();
        assert_eq!(idx.document_count().await.unwrap(), 0);
    }

    // --- M1: Vector search & hybrid fusion tests ---

    #[test]
    fn test_cosine_similarity_identical() {
        let a = vec![1.0, 2.0, 3.0];
        let b = vec![1.0, 2.0, 3.0];
        let sim = cosine_similarity(&a, &b);
        assert!(
            (sim - 1.0).abs() < 1e-6,
            "Identical vectors should have similarity ~1.0"
        );
    }

    #[test]
    fn test_cosine_similarity_orthogonal() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![0.0, 1.0, 0.0];
        let sim = cosine_similarity(&a, &b);
        assert!(
            sim.abs() < 1e-6,
            "Orthogonal vectors should have similarity ~0.0"
        );
    }

    #[test]
    fn test_cosine_similarity_opposite() {
        let a = vec![1.0, 2.0, 3.0];
        let b = vec![-1.0, -2.0, -3.0];
        let sim = cosine_similarity(&a, &b);
        assert!(
            (sim + 1.0).abs() < 1e-6,
            "Opposite vectors should have similarity ~-1.0"
        );
    }

    #[test]
    fn test_cosine_similarity_zero_vector() {
        let a = vec![0.0, 0.0, 0.0];
        let b = vec![1.0, 2.0, 3.0];
        let sim = cosine_similarity(&a, &b);
        assert_eq!(sim, 0.0, "Zero vector should produce similarity 0.0");
    }

    #[test]
    fn test_reciprocal_rank_fusion_basic() {
        let bm25 = vec![
            ("doc_a".to_string(), 10.0),
            ("doc_b".to_string(), 8.0),
            ("doc_c".to_string(), 5.0),
        ];
        let vec_results = vec![
            ("doc_b".to_string(), 0.95),
            ("doc_d".to_string(), 0.85),
            ("doc_a".to_string(), 0.80),
        ];

        let fused = reciprocal_rank_fusion(
            &bm25,
            &vec_results,
            60,
            FusionWeights {
                bm25: 1.0,
                vector: 1.0,
            },
        );

        // doc_a: rank 0 in BM25 (1/61) + rank 2 in vec (1/63)
        // doc_b: rank 1 in BM25 (1/62) + rank 0 in vec (1/61)
        // doc_b should be first (highest fused score) since it's top-2 in both lists
        assert_eq!(
            fused[0].0, "doc_b",
            "doc_b should be ranked first (top in both lists)"
        );
        assert_eq!(fused[1].0, "doc_a", "doc_a should be ranked second");
        // doc_c and doc_d appear in only one list each
        assert!(fused.len() == 4, "Should have 4 unique documents");
    }

    #[test]
    fn test_reciprocal_rank_fusion_disjoint() {
        let bm25 = vec![("doc_a".to_string(), 10.0), ("doc_b".to_string(), 8.0)];
        let vec_results = vec![("doc_c".to_string(), 0.9), ("doc_d".to_string(), 0.8)];

        let fused = reciprocal_rank_fusion(
            &bm25,
            &vec_results,
            60,
            FusionWeights {
                bm25: 1.0,
                vector: 1.0,
            },
        );
        assert_eq!(fused.len(), 4, "All 4 docs should appear");
        // With disjoint lists, rank-0 items from each list tie (1/61 each)
        // They should both be at top but order among ties is unspecified
        let top2_ids: Vec<&str> = fused[..2].iter().map(|(id, _)| id.as_str()).collect();
        assert!(top2_ids.contains(&"doc_a"));
        assert!(top2_ids.contains(&"doc_c"));
    }

    #[test]
    fn test_reciprocal_rank_fusion_empty() {
        let bm25: Vec<(String, f64)> = vec![];
        let vec_results: Vec<(String, f64)> = vec![];
        let fused = reciprocal_rank_fusion(
            &bm25,
            &vec_results,
            60,
            FusionWeights {
                bm25: 1.0,
                vector: 1.0,
            },
        );
        assert!(fused.is_empty(), "Empty inputs should produce empty output");
    }

    #[test]
    fn test_embedding_blob_roundtrip() {
        let original = vec![0.1_f32, -0.5, 1.0, 0.0, std::f32::consts::PI];
        let blob = embedding_to_blob(&original);
        let recovered = blob_to_embedding(&blob);
        assert_eq!(original.len(), recovered.len());
        for (a, b) in original.iter().zip(recovered.iter()) {
            assert!((a - b).abs() < 1e-7, "Values should roundtrip exactly");
        }
    }

    #[tokio::test]
    async fn test_fallback_to_bm25_without_embeddings() {
        // When no embedding provider is configured, hybrid/semantic queries
        // should gracefully fall back to BM25 keyword search.
        let (idx, _tmp) = create_test_index().await;

        idx.index_document(
            &sample_meta("sandbox.md", "Sandbox Isolation", DocType::Spec),
            "Agent Harbor provides sandbox isolation using Linux namespaces.",
        )
        .await
        .unwrap();

        // Query in Hybrid mode (default) without embedding provider
        let results = idx
            .query(
                "sandbox isolation",
                &QueryOptions {
                    mode: SearchMode::Hybrid,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(!results.is_empty(), "Hybrid should fall back to BM25");
        assert_eq!(results[0].document.id, "sandbox.md");
        // Match type should be Keyword since we fell back
        assert_eq!(results[0].match_type, MatchType::Keyword);

        // Semantic-only mode should also fall back gracefully
        let results = idx
            .query(
                "sandbox isolation",
                &QueryOptions {
                    mode: SearchMode::Semantic,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(
            !results.is_empty(),
            "Semantic mode should fall back to BM25 without provider"
        );
    }

    /// Test hybrid search with embeddings using the actual fastembed model.
    /// Requires model download (~22MB), run with: cargo test -- --ignored
    #[cfg(feature = "fastembed")]
    #[tokio::test]
    #[ignore = "requires fastembed model download (~22MB); run with --ignored"]
    async fn test_hybrid_search_beats_keyword() {
        use crate::FastEmbedProvider;

        let tmp = NamedTempFile::new().unwrap();
        let idx = SqliteSemanticIndex::open(tmp.path())
            .await
            .unwrap()
            .with_embeddings(Box::new(FastEmbedProvider::default_model().unwrap()));

        // Index documents
        idx.index_document(
            &sample_meta("agentharborfs.md", "AgentHarborFS", DocType::Spec),
            "AgentHarborFS is a FUSE-based filesystem that provides transparent file access interception for agents, enabling copy-on-write snapshots and audit logging of all file operations.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("sandbox.md", "Sandbox Isolation", DocType::Spec),
            "Agent Harbor provides sandbox isolation using Linux namespaces, seccomp filters, and filesystem overlays to contain agent operations safely.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("acp.md", "ACP Protocol", DocType::Spec),
            "The Agent Client Protocol (ACP) defines how agents communicate with the server via JSON-RPC over Unix sockets or WebSocket connections.",
        ).await.unwrap();

        idx.index_document(
            &sample_meta("memory.md", "Agent Memory", DocType::Memory),
            "The agent memory system stores conversation context, learned preferences, and project-specific knowledge in a persistent key-value store.",
        ).await.unwrap();

        // Semantic query: "how to isolate agent filesystem" should find agentharborfs and sandbox
        // even though the exact words don't match perfectly
        let hybrid_results = idx
            .query(
                "how to isolate agent filesystem",
                &QueryOptions {
                    mode: SearchMode::Hybrid,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(
            !hybrid_results.is_empty(),
            "Hybrid search should find results"
        );
        // Top results should be agentharborfs.md or sandbox.md (both are about filesystem/isolation)
        let top_ids: Vec<&str> =
            hybrid_results.iter().take(2).map(|r| r.document.id.as_str()).collect();
        assert!(
            top_ids.contains(&"agentharborfs.md") || top_ids.contains(&"sandbox.md"),
            "Top hybrid results should include filesystem/isolation docs, got: {:?}",
            top_ids
        );
        assert_eq!(hybrid_results[0].match_type, MatchType::Hybrid);
    }

    /// Test vector-only search using the actual fastembed model.
    /// Requires model download (~22MB), run with: cargo test -- --ignored
    #[cfg(feature = "fastembed")]
    #[tokio::test]
    #[ignore = "requires fastembed model download (~22MB); run with --ignored"]
    async fn test_vector_only_search() {
        use crate::FastEmbedProvider;

        let tmp = NamedTempFile::new().unwrap();
        let idx = SqliteSemanticIndex::open(tmp.path())
            .await
            .unwrap()
            .with_embeddings(Box::new(FastEmbedProvider::default_model().unwrap()));

        idx.index_document(
            &sample_meta("agentharborfs.md", "AgentHarborFS", DocType::Spec),
            "AgentHarborFS is a FUSE-based filesystem providing transparent file interception.",
        )
        .await
        .unwrap();

        idx.index_document(
            &sample_meta("acp.md", "ACP Protocol", DocType::Spec),
            "The Agent Client Protocol defines agent-server communication via JSON-RPC.",
        )
        .await
        .unwrap();

        let results = idx
            .query(
                "file system access and interception",
                &QueryOptions {
                    mode: SearchMode::Semantic,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert!(!results.is_empty(), "Vector search should find results");
        assert_eq!(
            results[0].document.id, "agentharborfs.md",
            "Vector search should rank AgentHarborFS highest for filesystem query"
        );
        assert_eq!(results[0].match_type, MatchType::Semantic);
    }

    /// Regression test for the per-statement commits of `index_document`: a
    /// document must land completely or not at all. The vocabulary step is
    /// made to fail by a trigger created through a second connection to the
    /// same database file (real SQLite, nothing mocked).
    #[tokio::test]
    async fn a_failure_while_indexing_leaves_no_partial_document() {
        let (idx, tmp) = create_test_index().await;
        let other = Connection::open(tmp.path()).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER refuse_terms BEFORE INSERT ON vocabulary
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .unwrap();

        let meta = sample_meta("partial.md", "Partial", DocType::Spec);
        let err = idx.index_document(&meta, "alpha beta gamma delta").await;
        assert!(
            err.is_err(),
            "the trigger must make the vocabulary step fail"
        );
        assert_eq!(
            idx.document_count().await.unwrap(),
            0,
            "no stored document without its terms"
        );
        let fts: i64 =
            other.query_row("SELECT COUNT(*) FROM chunks_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(fts, 0, "no FTS row without its document");

        // Negative control: with the trigger gone the same call succeeds, so
        // the failure above was the trigger and not the document.
        other.execute_batch("DROP TRIGGER refuse_terms;").unwrap();
        idx.index_document(&meta, "alpha beta gamma delta").await.unwrap();
        assert_eq!(idx.document_count().await.unwrap(), 1);
    }

    /// Regression test: the snippet window is counted in bytes and used to
    /// slice the document, which panicked inside a multi-byte character
    /// (`ah search` over a spec that has `✓` near a hit).
    #[test]
    fn snippets_cut_on_character_boundaries() {
        // Put a 3-byte character on both sides of the hit so that, whatever
        // the window, some window size cuts through one of them.
        let content = format!("{}{} needle {}{}", "✓".repeat(40), "a", "b", "✓".repeat(40));
        for window in 0..60 {
            let snippet = SqliteSemanticIndex::extract_snippet(&content, "needle", window);
            assert!(snippet.contains("needle"), "window {window}: {snippet}");
            // The fallback (no query word present) cuts at `window * 2` bytes.
            let fallback = SqliteSemanticIndex::extract_snippet(&content, "absent", window);
            assert!(!fallback.is_empty() || window == 0, "window {window}");
        }
    }

    #[test]
    fn snippet_offsets_survive_a_character_whose_lowercase_is_longer() {
        // 'İ' (2 bytes) lowercases to 'i̇' (3 bytes): offsets found in a
        // Unicode-lowercased copy would point past the hit in the original.
        let content = format!("{} needle here", "İ".repeat(30));
        let snippet = SqliteSemanticIndex::extract_snippet(&content, "NEEDLE", 8);
        assert!(snippet.contains("needle"), "{snippet}");
    }

    /// Why score fusion is the default: a keyword hit far ahead of the rest
    /// keeps its lead, where rank fusion lets chunks that are middling in both
    /// lists overtake it (measured on the evaluation set, SI-AREQ5).
    #[test]
    fn convex_fusion_keeps_a_strong_keyword_lead_that_rank_fusion_loses() {
        let weights = FusionWeights {
            bm25: 0.5,
            vector: 0.5,
        };
        // "def" defines the identifier: far ahead by keywords, third by
        // vectors. "cite1" and "cite2" only cite it, and lead by vectors.
        let bm25 = vec![
            ("def", 20.0),
            ("cite1", 2.0),
            ("cite2", 1.9),
            ("other", 1.0),
        ];
        let vectors = vec![
            ("cite1", 0.62),
            ("cite2", 0.61),
            ("def", 0.55),
            ("noise", 0.20),
        ];
        let convex = convex_fusion(&bm25, &vectors, weights);
        assert_eq!(convex[0].0, "def", "{convex:?}");
        let rrf = reciprocal_rank_fusion(&bm25, &vectors, 60, weights);
        assert_ne!(rrf[0].0, "def", "rank fusion loses the lead: {rrf:?}");
        // A leg of one candidate, or of equal scores, normalises to 1.
        let one = convex_fusion(&[("a", 3.0)], &[], weights);
        assert_eq!(one, vec![("a", 0.5)]);
    }
}
