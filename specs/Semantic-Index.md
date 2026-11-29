---
title: Semantic Index
status: Draft
last_updated: 2026-11-26
---

# Semantic Index

## Summary

The Semantic Index is the foundational knowledge retrieval layer for Agent Harbor. It provides hybrid BM25 + vector search over project documents (specs, milestone files, code documentation, dependency docs) so that agents — and the Manager Agent in particular — can locate relevant information by concept rather than filename. The default implementation uses SQLite with FTS5 for keyword search and sqlite-vec for vector similarity, requiring no external services.

## Goals

- Provide a single query interface that combines keyword (BM25) and semantic (vector) search with reciprocal rank fusion.
- Index all project knowledge: specs, `.milestones.org` files, code comments, dependency documentation from [Local-Docs](../milestones/Local-Docs.milestones.org).
- Support incremental updates: watch for file changes and re-index only affected documents.
- Remain pluggable: alternative backends (Qdrant, pgvector, Chroma) can replace the default without changing callers.
- Supply domain vocabulary for downstream consumers such as [Voice Transcription](Voice-Transcription.md) transcription correction.

## Non-Goals

- Replacing full-text code search tools (ripgrep, tree-sitter queries). The Semantic Index targets _documentation and knowledge_, not raw source lines.
- Storing experiential or accumulated knowledge — that is the domain of [Agent Memory](Agent-Memory.md).
- Real-time streaming search (queries are request/response).

## Authoritative Requirements: Search That Understands Concepts

The index is used by agents and the Manager to find specs by concept. These requirements were approved by the operator on 2026-11-26. Delivery is planned in [the Semantic Index embeddings milestones](../milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org).

### SI-AREQ1: Search ranks by meaning, and never silently drops to keywords

**Outcome.** Where an embedding provider is configured, `ah search` fuses keyword and vector ranking. When it cannot (no provider, endpoint down, documents not yet embedded), the output says it is keyword-only and why.

**Why.** A query phrased as a question ("how does the manager remember past decisions") should reach the spec that answers it. Today every query is keyword-only and nothing says so.

**Observed by.** Retrieval evaluation ([SI-AREQ5](#si-areq5-retrieval-quality-is-measured-against-our-own-specs)) and a test that a provider outage prints the keyword-only notice.

### SI-AREQ2: Embeddings can come from a self-hosted endpoint on a fleet GPU host

**Outcome.** A workspace may point the index at an OpenAI-compatible embeddings endpoint that it hosts, such as a GPU server of the fleet. The local ONNX model remains the offline default. Each stored vector records the model and dimension that produced it, and a change of model re-embeds the affected documents.

**Why.** A larger model on fleet hardware gives better retrieval than the small local one, without sending repository text to a third party.

**Observed by.** An integration test against a real endpoint process, a re-embedding test on model change, and the evaluation of SI-AREQ5 run per model.

### SI-AREQ3: Long documents are retrievable by section

**Outcome.** A document is split into heading-aware chunks (`chunk_size` and `chunk_overlap` of the configuration below). A result names the document, the section and its anchor. A query for a term defined in the middle of a very long spec finds that section.

**Why.** One vector for a 4,700-line spec cannot represent it, and keyword hits in a long document bury the defining section.

**Observed by.** Evaluation queries whose target is a section deep inside the longest specs.

### SI-AREQ4: A search covers the whole workspace once

**Outcome.** One query fans out over every repository of the workspace, names the repository of each result, and lists a document once although a mirror (such as `specs/Public/`) exposes it twice.

**Why.** Agents work across repositories, and duplicates fill the top results.

**Observed by.** A multi-repository fixture test, and a check that no result path repeats under a mirror.

### SI-AREQ5: Retrieval quality is measured against our own specs

**Outcome.** A committed evaluation set of queries with known target sections, covering natural-language questions, identifiers (`FM-AREQ22`) and exact phrases, reports recall@5 and recall@10 per query class for a given configuration. The keyword-only result is the recorded baseline, and vector or hybrid search must not fall below it on any class. The margin it must exceed on natural-language queries is set from the first measurement and recorded here.

**Why.** Vendor benchmarks do not transfer to this corpus. The choice of model and of the fusion weights needs a measure that the operator can read.

**Observed by.** The evaluation's report, produced by a test target and compared across models.

#### Keyword-only baseline

The baseline is the keyword-only configuration (`ah search --mode keyword`) over the documents `ah search reindex` indexes for this repository, each document once, run against the committed evaluation set ([Retrieval Evaluation](#retrieval-evaluation)). Recall is scored by document until the index returns chunks.

| Query class      | Queries | Recall@5     | Recall@10    |
| ---------------- | ------- | ------------ | ------------ |
| natural_language | 21      | 4/21 (0.19)  | 5/21 (0.24)  |
| identifier       | 16      | 16/16 (1.00) | 16/16 (1.00) |
| exact_phrase     | 13      | 11/13 (0.85) | 11/13 (0.85) |

Margin (natural_language, recall@10): 0.25

A vector or hybrid configuration must exceed the baseline's natural-language recall@10 by at least the margin (an absolute fraction of the queries of that class), and must not fall below the baseline in any other cell. The margin is about five of the natural-language queries, which is more than the difference one rephrased query makes. `sie1_keyword_baseline_is_recorded` fails when a fresh run differs from this table, which happens when a spec change moves a ranking: record the new run with `just eval-semantic-index`.

### SI-AREQ6: Document text goes only to endpoints a trusted configuration names

**Outcome.** The embedding endpoint is set only by a trusted configuration layer, and a repository's own configuration cannot redirect its documents to another endpoint. The call is authenticated like other model access of the workspace.

**Why.** Embedding sends repository text out of the process, which is the exposure that the repository LLM policy governs.

**Observed by.** A configuration-layer test that a repository-level endpoint is refused.

## Retrieval Evaluation

Serves: [SI-AREQ5](#si-areq5-retrieval-quality-is-measured-against-our-own-specs).

The evaluation set is `crates/ah-semantic-index/eval/queries.json`. Each query has an id, a class, the query text exactly as it is given to the search, and a target: the path of a document and the heading text of the section that answers it.

| Class              | What the query is                                                              | The target section     |
| ------------------ | ------------------------------------------------------------------------------ | ---------------------- |
| `natural_language` | A question or description in the asker's own words, not copied from the target | answers it             |
| `identifier`       | An identifier such as `FM-AREQ22`                                              | defines the identifier |
| `exact_phrase`     | A phrase quoted from the target                                                | contains the phrase    |

The set is drawn from this repository's specs, including sections deep inside the longest ones. A target that no longer exists would count every configuration as missing it, so the set is checked against the documents (every path and heading exists, an identifier or phrase occurs in its section, ids are unique), and a stale set fails its test.

A search configuration is evaluated by asking it for the top ten places for each query. A query is answered at rank _k_ when the target is among the first _k_ distinct results. Recall@5 and recall@10 are the fractions of a class's queries answered, reported per class. A result that names no section matches a target on the document alone; a result that names a section must name the target's. The corpus is the documents `ah search reindex` indexes, each once: a mirror such as `specs/Public/` is not counted a second time ([SI-AREQ4](#si-areq4-a-search-covers-the-whole-workspace-once)).

Only configurations that can actually run are evaluated. Asking for hybrid or semantic mode on an index without an embedding provider is an error, never a silent keyword run ([SI-AREQ1](#si-areq1-search-ranks-by-meaning-and-never-silently-drops-to-keywords)).

### Implementation

- [evaluation.rs](../crates/ah-semantic-index/src/evaluation.rs): the set, the scoring, the report and the reader of the baseline above.
- [evaluate.rs](../crates/ah-semantic-index/examples/evaluate.rs), run as `just eval-semantic-index [--misses]`: prints the report of the current checkout.

### Key Integration Tests

- [sie1_evaluation.rs](../crates/ah-semantic-index/tests/sie1_evaluation.rs): recall per class over a fixture repository with known answers (mirror link included), the soundness of the committed set, and the equality of the recorded baseline with a fresh keyword-only run.

## Architecture

```
┌────────────────────────────────────────────────────────────────┐
│                      Query API                                  │
│   query(text, filters?) → Vec<RankedResult>                     │
└────────────┬───────────────────────────────┬────────────────────┘
             │                               │
     ┌───────▼────────┐            ┌─────────▼──────────┐
     │  BM25 Search   │            │  Vector Search      │
     │  (FTS5)        │            │  (sqlite-vec)       │
     └───────┬────────┘            └─────────┬──────────┘
             │                               │
             └───────────┬───────────────────┘
                         │
                ┌────────▼─────────┐
                │  Reciprocal Rank │
                │  Fusion (RRF)    │
                └────────┬─────────┘
                         │
                ┌────────▼─────────┐
                │  Ranked Results  │
                │  with Snippets   │
                └──────────────────┘
```

## Abstract `SemanticIndex` Trait

All search backends implement this trait. The Manager Agent and other consumers depend only on the trait, never on a concrete backend.

```typescript
interface DocumentMeta {
  id: string;
  source_path: string; // e.g. "specs/ACP.md"
  doc_type: DocType; // spec | milestone | code_doc | dependency_doc
  title: string;
  last_modified: Date;
  tags?: string[];
}

interface RankedResult {
  document: DocumentMeta;
  score: number; // 0.0–1.0 fused relevance
  snippet: string; // best-matching excerpt
  match_type: 'keyword' | 'semantic' | 'hybrid';
}

interface QueryOptions {
  doc_types?: DocType[]; // filter by document type
  tags?: string[]; // filter by tags
  limit?: number; // max results (default 10)
  min_score?: number; // relevance threshold
}

interface SemanticIndex {
  /** Add or replace a document in the index. */
  index_document(meta: DocumentMeta, content: string): Promise<void>;

  /** Query the index with natural language. */
  query(text: string, options?: QueryOptions): Promise<RankedResult[]>;

  /** Remove a document by ID. */
  remove(id: string): Promise<void>;

  /** Re-index a document if its content has changed (no-op if unchanged). */
  update(meta: DocumentMeta, content: string): Promise<boolean>;

  /** Return the full domain vocabulary extracted from indexed documents. */
  vocabulary(): Promise<string[]>;
}
```

## Default Implementation: SQLite + sqlite-vec + FTS5

Agent Harbor already ships SQLite for task and session persistence. The Semantic Index reuses the same database (or a dedicated sidecar file) with two additional virtual tables.

### Schema

```sql
-- Full-text search via FTS5
CREATE VIRTUAL TABLE docs_fts USING fts5(
  title, content, tags,
  content='documents', content_rowid='rowid',
  tokenize='porter unicode61'
);

-- Vector embeddings via sqlite-vec
CREATE VIRTUAL TABLE docs_vec USING vec0(
  embedding float[384]   -- dimension matches the embedding model
);

-- Metadata table
CREATE TABLE documents (
  rowid    INTEGER PRIMARY KEY,
  id       TEXT UNIQUE NOT NULL,
  source_path TEXT NOT NULL,
  doc_type TEXT NOT NULL,
  title    TEXT NOT NULL,
  content  TEXT NOT NULL,
  content_hash TEXT NOT NULL,   -- SHA-256 for change detection
  last_modified TEXT NOT NULL,
  tags     TEXT,                -- JSON array
  indexed_at TEXT NOT NULL
);

-- Domain vocabulary (extracted terms for ASR correction)
CREATE TABLE vocabulary (
  term       TEXT PRIMARY KEY,
  frequency  INTEGER NOT NULL,
  doc_count  INTEGER NOT NULL
);
```

### Query Flow

1. **BM25 leg**: Execute FTS5 `MATCH` query, retrieve top-K results with `bm25()` scores.
2. **Vector leg**: Embed the query text, execute `knn_search` on `docs_vec`, retrieve top-K results with cosine similarity scores.
3. **Fusion**: Apply Reciprocal Rank Fusion (RRF) with k=60 to merge both ranked lists.
4. **Snippet extraction**: For each fused result, extract the best-matching text window (±150 chars around the highest-scoring BM25 match).
5. **Return**: Sorted `RankedResult[]` with scores, snippets, and metadata.

### Configuration

```toml
[semantic_index]
backend = "sqlite"               # "sqlite" | "qdrant" | "pgvector" | "chroma"
db_path = ".ah/semantic-index.db"  # per-repository; workspace searches fan out to all repos
embedding_model = "all-MiniLM-L6-v2"  # local sentence-transformers model
embedding_dim = 384
bm25_weight = 0.4                # weight in RRF fusion
vector_weight = 0.6
max_results = 20
chunk_size = 512                 # tokens per chunk for long documents
chunk_overlap = 64
```

## Embedding Model Abstraction

```typescript
interface EmbeddingProvider {
  /** Embed a single text string. */
  embed(text: string): Promise<Float32Array>;

  /** Batch embed for efficiency during bulk indexing. */
  embed_batch(texts: string[]): Promise<Float32Array[]>;

  /** Dimension of the output vectors. */
  dimension(): number;
}
```

### Built-in Providers

| Provider        | Model                  | Dimension | Latency   | Notes                             |
| --------------- | ---------------------- | --------- | --------- | --------------------------------- |
| Local (default) | all-MiniLM-L6-v2       | 384       | ~5ms/doc  | Runs via ONNX Runtime, no network |
| OpenAI          | text-embedding-3-small | 1536      | ~50ms/doc | Requires API key                  |
| Voyage          | voyage-code-2          | 1024      | ~40ms/doc | Optimized for code                |

The local provider is the default because it requires no API keys, works offline, and is fast enough for project-scale corpora (typically <10K documents).

## Incremental Updates

The index stays fresh through a file-watcher + content-hash strategy:

1. **File watcher**: A background process (or on-demand scan) monitors indexed directories for changes using filesystem notifications or polling.
2. **Content hash**: Each indexed document stores a SHA-256 hash of its content. On re-scan, only documents with changed hashes are re-indexed.
3. **Deletion detection**: Documents whose source files no longer exist are removed from the index.
4. **Batch re-index**: On first run or after `semantic-index rebuild`, all documents are indexed from scratch.

### Watched Paths

By default, the index watches:

- `specs/` — project specifications
- `.ah/loop-state/` — active task state
- Local-Docs output directory — dependency documentation (see [Local-Docs](../milestones/Local-Docs.milestones.org))

Additional paths can be configured:

```toml
[semantic_index.watch]
paths = ["specs/", "docs/", ".ah/"]
ignore = ["node_modules/", "target/", ".git/"]
poll_interval_secs = 30
```

## Integration with Local-Docs

The [Local-Docs](../milestones/Local-Docs.milestones.org) system generates docsets for project dependencies (Rust crates, npm packages, Python libraries). The Semantic Index consumes these docsets:

1. Local-Docs builds docsets from source (Nix store, Cargo cache, etc.).
2. The Semantic Index ingests docset entries as `dependency_doc` type documents.
3. When `flake.lock` changes and Local-Docs rebuilds affected docsets, the Semantic Index detects the content-hash changes and re-indexes.

This means agents can query "how does tokio spawn a task" and get results from both project specs _and_ dependency documentation.

## Domain Vocabulary Extraction

The index maintains a `vocabulary` table of domain-specific terms extracted from indexed documents. This vocabulary serves two purposes:

1. **Query expansion**: Recognizing that "CoW" means "Copy-on-Write" in the project context.
2. **Transcription correction**: The [Voice Transcription](Voice-Transcription.md) uses this vocabulary to correct ASR errors on domain terms (e.g., "agent FS" misheard as "agent office").

Vocabulary extraction runs as a post-indexing step:

- Extract capitalized terms, camelCase/PascalCase identifiers, and acronyms.
- Track term frequency and document count.
- Export as a flat list for ASR integration.

## Alternative Backends

The `SemanticIndex` trait enables swapping the storage backend without changing any caller code.

| Backend          | Use Case                     | Trade-offs                                    |
| ---------------- | ---------------------------- | --------------------------------------------- |
| SQLite (default) | Single-machine, no infra     | Limited to ~100K docs, single-writer          |
| Qdrant           | Team/cloud deployment        | Requires separate service, supports filtering |
| pgvector         | PostgreSQL-based deployments | Leverages existing Postgres, good at scale    |
| Chroma           | Python-heavy workflows       | Easy Python integration, less Rust-friendly   |

Backend selection is a configuration change:

```toml
[semantic_index]
backend = "qdrant"

[semantic_index.qdrant]
url = "http://localhost:6333"
collection = "agent-harbor-docs"
```

## Crate Architecture

The Semantic Index is implemented across three crate layers, separating project-agnostic search algorithms from Agent Harbor–specific conventions. See [Repository Layout](Repository-Layout.md) for the full workspace map.

### `semantic-search` — Project-Agnostic Search Library

A general-purpose hybrid search library with **no Agent Harbor dependencies**. This crate is potentially publishable as a standalone library.

| Responsibility              | Details                                                               |
| --------------------------- | --------------------------------------------------------------------- |
| Hybrid BM25 + vector search | SQLite FTS5 for keywords, sqlite-vec for vectors, RRF fusion          |
| `SearchIndex` trait         | Abstract trait: `index_document()`, `query()`, `remove()`, `update()` |
| `EmbeddingProvider` trait   | Abstract embedding: local ONNX (all-MiniLM-L6-v2), OpenAI, Voyage     |
| SQLite backend              | Default `SqliteSearchIndex` implementation                            |
| Chunking                    | Configurable chunk-size/overlap for long documents                    |
| Vocabulary extraction       | Extract capitalized terms, camelCase, acronyms from indexed content   |

```rust
// crates/semantic-search/src/lib.rs
pub trait SearchIndex: Send + Sync {
    fn index_document(&self, meta: DocumentMeta, content: &str) -> Result<()>;
    fn query(&self, text: &str, options: &QueryOptions) -> Result<Vec<RankedResult>>;
    fn remove(&self, id: &str) -> Result<()>;
    fn update(&self, meta: DocumentMeta, content: &str) -> Result<bool>;
    fn vocabulary(&self) -> Result<Vec<VocabularyTerm>>;
}

pub trait EmbeddingProvider: Send + Sync {
    fn embed(&self, text: &str) -> Result<Vec<f32>>;
    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;
    fn dimension(&self) -> usize;
}
```

This crate depends only on `rusqlite`, `sqlite-vec`, and optionally `ort` (ONNX Runtime) for local embeddings. It knows nothing about specs, `.milestones.org` files, or Agent Harbor conventions.

### `ah-doc-index` — Agent Harbor Document Indexing

A higher-level crate that understands Agent Harbor's **document conventions**: Markdown specs with frontmatter, `.milestones.org` files, heading structure, cross-reference links, and the Glossary. It builds on `semantic-search` and adds:

| Responsibility           | Details                                                                                       |
| ------------------------ | --------------------------------------------------------------------------------------------- |
| Document parsers         | Markdown with YAML frontmatter, Org-mode `.milestones.org`, docset entries                    |
| Heading-aware chunking   | Splits documents at headings, preserving heading hierarchy as context                         |
| Link extraction          | "Must-read" links (direct `[spec](path)` references) vs "suggested reads" (mentioned in text) |
| Cross-reference graph    | Builds a directed graph of spec relationships from extracted links                            |
| `DocType` classification | `spec`, `plan`, `code_doc`, `dependency_doc`, `memory`                                        |
| Dependency doc ingestion | Consumes docsets from [Local-Docs](../milestones/Local-Docs.milestones.org)                   |

```rust
// crates/ah-doc-index/src/lib.rs

/// A parsed link from a document to another.
pub struct DocLink {
    pub target_path: String,
    pub strength: LinkStrength,   // MustRead, Suggested, Mentioned
    pub anchor_text: String,
    pub source_heading: Option<String>,
}

pub enum LinkStrength {
    /// Explicit cross-reference in "Cross-References" or "Related Specs" section
    MustRead,
    /// Inline link within body text
    Suggested,
    /// Bare mention of a filename or concept
    Mentioned,
}

pub struct AhDocIndex {
    search: Box<dyn SearchIndex>,
    // ...
}

impl AhDocIndex {
    /// Index a spec file, extracting headings, links, and frontmatter.
    pub fn index_spec(&self, path: &Path) -> Result<()>;

    /// Index a .milestones.org file, extracting milestones and properties.
    pub fn index_status_file(&self, path: &Path) -> Result<()>;

    /// Index dependency docs from a Local-Docs docset.
    pub fn index_docset(&self, docset_path: &Path) -> Result<()>;

    /// Return the cross-reference graph for all indexed documents.
    pub fn cross_reference_graph(&self) -> Result<DocGraph>;

    /// Query with Agent Harbor semantics (e.g., boost spec matches, include link context).
    pub fn query(&self, text: &str, options: &QueryOptions) -> Result<Vec<RankedResult>>;
}
```

This crate depends on `semantic-search`, `pulldown-cmark` (Markdown parsing), and a lightweight Org-mode parser. It remains a library crate — no CLI, no async runtime dependency beyond what `semantic-search` requires.

### Integration with `ah-core`

`ah-core` depends on `ah-doc-index` and wires it into the Agent Harbor runtime:

- **Manager Agent context assembly**: `ah-core` calls `ah-doc-index::query()` during task routing to find relevant specs, then formats them for the implementation agent's prompt.
- **Agent Memory**: Memory entries are indexed via `ah-doc-index` with `doc_type: "memory"`, reusing the same search infrastructure.
- **Incremental updates**: `ah-core` runs the file watcher and triggers `ah-doc-index` re-indexing when specs or milestone files change.
- **Vocabulary export**: `ah-core` exposes the domain vocabulary to the voice/audio subsystem for transcription correction.

`ah-core` does **not** re-export the search traits — consumers that need direct search access depend on `semantic-search` or `ah-doc-index` directly.

### CLI Integration (`ah-cli`)

The `ah search` command provides unified access to the Semantic Index:

```bash
# Search across all indexed content (specs, docs, memory, code docs)
ah search "how does session forking work"

# Search across agent sessions (federated across servers and executors)
ah search --sessions "database migration retry"

# Limit search scope
ah search --specs "ACP bridge configuration"
ah search --docs "tokio spawn task"
ah search --memory "authentication decisions"
ah search --code "SnapshotProvider"

# Combine scopes
ah search --specs --memory "sandbox filesystem isolation"

# Control output
ah search --limit 5 --format json "workspace detection"

# Rebuild the entire index
ah search reindex

# Show index statistics
ah search reindex --stats

# Show cross-reference graph for a spec
ah search refs specs/ACP.md

# Find orphaned specs (no incoming links)
ah search orphans
```

These commands delegate to `ah-core` APIs. The same search infrastructure is used by the Manager Agent's task routing logic, ensuring consistency between interactive CLI use and autonomous agent operation. For live agent session discovery across upstream servers and executors, see [Federated Session Search](Federated-Session-Search.md).

### Crate Dependency Graph

```
semantic-search           (project-agnostic: hybrid search, embeddings, vocabulary)
      │
ah-doc-index              (AH-specific: spec parsing, link extraction, cross-refs)
      │
ah-core                   (runtime integration: watcher, memory indexing, context assembly)
      │
ah-cli                    (user-facing: `ah search` subcommands)
```

## Cross-References

- [Federated Session Search](Federated-Session-Search.md) — fleet-wide session search across servers and executors, with on-the-fly native session conversion
- [Remote Mode](Remote-Mode.md) — connected servers mode and persistent daemon architecture
- [Manager Agent](Manager-Agent.md) — primary consumer; uses the index for task routing and context assembly
- [Agent Memory](Agent-Memory.md) — stores experiential knowledge; uses the index for semantic recall
- [Voice Transcription](Voice-Transcription.md) — uses domain vocabulary for transcription error correction
- [Local-Docs](../milestones/Local-Docs.milestones.org) — source of dependency documentation for indexing
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — the execution framework that agents operate within
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
