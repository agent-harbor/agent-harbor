---
title: Semantic Index
status: Draft
last_updated: 2026-12-19
---

# Semantic Index

## Summary

The Semantic Index is the foundational knowledge retrieval layer for Agent Harbor. It provides hybrid BM25 + vector search over project documents (specs, milestone files, code documentation, dependency docs) so that agents — and the Manager Agent in particular — can locate relevant information by concept rather than filename. The default implementation uses SQLite with FTS5 for keyword search and sqlite-vec for vector similarity, requiring no external services.

## Goals

- Provide a single query interface that combines keyword (BM25) and semantic (vector) search with score fusion.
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

The baseline is the keyword-only configuration (`ah search --mode keyword`) over the documents `ah search reindex` indexes for this repository, each document once, run against the committed evaluation set and scored by section ([Retrieval Evaluation](#retrieval-evaluation)).

| Query class      | Queries | Recall@5     | Recall@10    |
| ---------------- | ------- | ------------ | ------------ |
| natural_language | 21      | 8/21 (0.38)  | 10/21 (0.48) |
| identifier       | 16      | 16/16 (1.00) | 16/16 (1.00) |
| exact_phrase     | 13      | 13/13 (1.00) | 13/13 (1.00) |

Re-recorded 2026-12-03: spec changes since the first record moved one natural-language target from the top five to the second five; recall@10, which the margin is set on, is unchanged.

Margin (natural_language, recall@10): 0.25

A vector or hybrid configuration must exceed the baseline's natural-language recall@10 by at least the margin (an absolute fraction of the queries of that class), and must not fall below the baseline in any other cell. The margin is about five of the natural-language queries, which is more than the difference one rephrased query makes. `sie1_keyword_baseline_is_recorded` fails when a fresh run differs from this table, which happens when a spec change moves a ranking: record the new run with `just eval-semantic-index`.

#### Vector and hybrid results

The same evaluation with the vectors of a local model, over the same index (recall@5 / recall@10, as a fraction of the class's queries). Measured 2026-11-29 on the repository's specs; indexing embedded every chunk on two ONNX Runtime threads.

| Configuration                             | natural_language | identifier  | exact_phrase | Indexing |
| ----------------------------------------- | ---------------- | ----------- | ------------ | -------- |
| Keyword-only baseline                     | 0.43 / 0.48      | 1.00 / 1.00 | 1.00 / 1.00  | —        |
| all-MiniLM-L6-v2, vectors only            | 0.33 / 0.48      | 0.00 / 0.12 | 0.69 / 0.69  | 13 min   |
| all-MiniLM-L6-v2, rank fusion 0.4 / 0.6   | 0.52 / 0.67      | 0.12 / 0.12 | 0.85 / 0.85  | 13 min   |
| all-MiniLM-L6-v2, rank fusion 0.5 / 0.5   | 0.52 / 0.62      | 0.81 / 0.94 | 0.92 / 0.92  | 13 min   |
| all-MiniLM-L6-v2, rank fusion 0.8 / 0.2   | 0.48 / 0.52      | 0.81 / 1.00 | 0.92 / 1.00  | 13 min   |
| all-MiniLM-L6-v2, score fusion 0.5 / 0.5  | 0.52 / 0.57      | 1.00 / 1.00 | 1.00 / 1.00  | 13 min   |
| bge-small-en-v1.5, vectors only           | 0.43 / 0.52      | 0.12 / 0.25 | 0.69 / 0.69  | 63 min   |
| bge-small-en-v1.5, score fusion 0.5 / 0.5 | 0.57 / 0.57      | 1.00 / 1.00 | 1.00 / 1.00  | 63 min   |
| bge-small-en-v1.5, rank fusion 0.5 / 0.5  | 0.57 / 0.62      | 0.88 / 1.00 | 0.92 / 1.00  | 63 min   |

Score fusion with equal weights is the default because it is the only configuration measured that keeps every class at or above the baseline; rank fusion with more weight on vectors finds more natural-language targets and loses identifiers to chunks that merely cite them. The default local model stays all-MiniLM-L6-v2: bge-small-en-v1.5 does no better here at almost five times the indexing time.

#### Self-hosted model comparison

The same evaluation with the vectors of models served on a GPU (recall@5 / recall@10), for [SIE4](../milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org)'s choice of model. Measured 2026-11-29 and 30 on the repository's specs (16254 chunks) on one RTX 3090: the Qwen3 models under vLLM 0.11.0 (8B with FP8 weights), bge-m3 under llama.cpp's `llama-server` (FP16, build b8983), through a minimal HTTP client attached to the index before the OpenAI-compatible provider landed. Every query and document was embedded the same way, without the query instruction Qwen3-Embedding is trained with, which the provider cannot send. The last row is the chosen model measured again through the provider.

| Configuration                                               | natural_language | identifier  | exact_phrase | Indexing |
| ----------------------------------------------------------- | ---------------- | ----------- | ------------ | -------- |
| Keyword-only baseline                                       | 0.43 / 0.48      | 1.00 / 1.00 | 1.00 / 1.00  | —        |
| bge-m3, vectors only                                        | 0.76 / 0.81      | 0.06 / 0.25 | 0.85 / 0.92  | 12 min   |
| bge-m3, score fusion 0.5 / 0.5                              | 0.81 / 0.81      | 0.88 / 1.00 | 0.92 / 1.00  | 12 min   |
| Qwen3-Embedding-0.6B, vectors only                          | 0.62 / 0.81      | 0.00 / 0.00 | 0.46 / 0.69  | 10 min   |
| Qwen3-Embedding-0.6B, score fusion 0.5 / 0.5                | 0.81 / 0.81      | 1.00 / 1.00 | 1.00 / 1.00  | 10 min   |
| Qwen3-Embedding-4B, vectors only                            | 0.67 / 0.86      | 0.00 / 0.00 | 0.38 / 0.46  | 21 min   |
| Qwen3-Embedding-4B, score fusion 0.5 / 0.5                  | 0.71 / 0.76      | 1.00 / 1.00 | 0.92 / 1.00  | 21 min   |
| Qwen3-Embedding-8B, vectors only                            | 0.62 / 0.71      | 0.00 / 0.00 | 0.46 / 0.54  | 46 min   |
| Qwen3-Embedding-8B, score fusion 0.5 / 0.5                  | 0.71 / 0.76      | 1.00 / 1.00 | 0.92 / 1.00  | 46 min   |
| Qwen3-Embedding-0.6B, score fusion 0.5 / 0.5, provider (\*) | 0.76 / 0.90      | 1.00 / 1.00 | 1.00 / 1.00  | 114 min  |

(\*) 2026-12-28, the OpenAI-compatible provider against `llama-server` serving the Q8_0 GGUF of the model, on 18128 chunks of a later revision of the specs; that server embedded about 2.6 chunks a second on the shared GPU, so the indexing time measures the server, not the model.

Qwen3-Embedding-0.6B is the chosen model: it is the only candidate measured that meets the target in every cell (at recall@5, bge-m3 loses identifiers and the 4B and 8B models lose exact phrases), and the smallest. With the query instruction, the 8B model's vectors alone reach 0.90 natural-language recall@10 and the 4B model's hybrid keeps every class at the baseline; whether providers should send it is a deliverable of SIE7.

The target of SI-AREQ5 (natural-language recall@10 of 0.48 + 0.25 = 0.73, no other class below the baseline) asks that a vector or hybrid configuration beat the baseline, not that the offline default does. It is met through the OpenAI-compatible provider by the self-hosted model of [SIE4](../milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org), which records its result. The offline default's own result, below the target, is recorded next. Rows are produced by `just eval-semantic-index --mode hybrid --fusion convex|rrf --weights <bm25>,<vector>`.

#### Offline default result

The local model all-MiniLM-L6-v2 with the default fusion (score fusion, 0.5 / 0.5), in hybrid mode, over the documents and query set of the baseline. Its natural-language recall@10 is 0.57, below the target of 0.73; every other class is at the baseline. `sie3_local_default_result_is_recorded` fails when a fresh run differs from this table: record the new run with `just eval-semantic-index --mode hybrid`.

| Query class      | Queries | Recall@5     | Recall@10    |
| ---------------- | ------- | ------------ | ------------ |
| natural_language | 21      | 11/21 (0.52) | 12/21 (0.57) |
| identifier       | 16      | 16/16 (1.00) | 16/16 (1.00) |
| exact_phrase     | 13      | 13/13 (1.00) | 13/13 (1.00) |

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

A search configuration is evaluated by asking it for the top ten places for each query. A query is answered at rank _k_ when the target is among the first _k_ distinct results. Recall@5 and recall@10 are the fractions of a class's queries answered, reported per class. A result answers a target when it is in the target's document and the target's heading is on the result's heading path ([Chunking](#chunking)): a result in a subsection is inside the section, and a result from the text before a document's first heading answers no section. The corpus is the documents `ah search reindex` indexes, each once although a mirror such as `specs/Public/` exposes it twice ([Scanning](#scanning)).

Only configurations that can actually run are evaluated. Asking for hybrid or semantic mode on an index without an embedding provider is an error, never a silent keyword run ([SI-AREQ1](#si-areq1-search-ranks-by-meaning-and-never-silently-drops-to-keywords)).

### Implementation

- [evaluation.rs](../crates/ah-semantic-index/src/evaluation.rs): the set, the scoring, the report and the reader of the baseline above.
- [chunking.rs](../crates/ah-semantic-index/src/chunking.rs): headings, sections and anchors, which the scoring shares with the index.
- [embedding.rs](../crates/ah-semantic-index/src/embedding.rs): the local and OpenAI-compatible providers, and the endpoint's validation.
- [settings.rs](../crates/ah-semantic-index/src/settings.rs) and [semantic_index.rs](../crates/ah-config-types/src/semantic_index.rs): the `[semantic-index]` section, its trusted-scope rules and the settings they produce.
- [workspace.rs](../crates/ah-semantic-index/src/workspace.rs): the indexes of a workspace's repositories, queried as one ([Workspace Search](#workspace-search)).
- [evaluate.rs](../crates/ah-semantic-index/examples/evaluate.rs), run as `just eval-semantic-index [--misses] [--ranks]`: prints the report of the current checkout, and optionally the queries not found or every query's rank.

### Key Integration Tests

- [sie1_evaluation.rs](../crates/ah-semantic-index/tests/sie1_evaluation.rs): recall per class over a fixture repository with known answers (mirror link included), the soundness of the committed set, and the equality of the recorded baseline with a fresh keyword-only run.
- [sie2_chunking.rs](../crates/ah-semantic-index/tests/sie2_chunking.rs): a term defined deep in a long spec finds its section, a mirrored document appears once, an index built before chunking is chunked when opened, and re-indexing replaces a document's chunks.
- [sie3_embeddings.rs](../crates/ah-semantic-index/tests/sie3_embeddings.rs): hybrid search through an endpoint with its key, the keyword-only notice when the endpoint refuses connections, a repository's endpoint refused with nothing sent to it, a change of model re-embedding every chunk and comparing only vectors of the new model, the evaluation of SI-AREQ5 through the endpoint provider over this repository's specs, and (run explicitly) the recorded result of the offline default.
- [sie4_endpoint.rs](../crates/ah-semantic-index/tests/sie4_endpoint.rs): the self-hosted endpoint through the OpenAI-compatible provider: vectors of the model's dimension, and the SI-AREQ5 target over this repository's specs, both run explicitly against the real endpoint and failing when none is configured. Their checks are proven against the stub first: a wrong dimension, a missing key and degenerate vectors are refused, a perfect model meets the target and a useless one misses it.
- [semantic_index_floor.rs](../crates/ah-config-types/tests/semantic_index_floor.rs): the trusted-scope rule through the real configuration loader.
- [sie5_workspace.rs](../crates/ah-semantic-index/tests/sie5_workspace.rs): one query over three repositories returns sections of each, named by repository and ordered by fused score; a document one repository links from another is listed once, under its own repository; a repository without vectors makes the query keyword-only and is named.
- [sie5_workspace_search.rs](../crates/ah-cli/tests/sie5_workspace_search.rs): `ah search` in a Reprobuild workspace lists its repositories with the real `repro`; with no repository marked first-party it searches the one it runs in and says so, it refuses under `third-party/`, and outside a workspace it searches the one repository.
- `crates/ah-cli/src/search.rs` tests (`sec965_*`): only entries marked first-party outside `third-party/` are searched; a third-party repository's text is in no result, whether its entry claims first-party or a searched repository links to its files.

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
                │  Convex score    │
                │  fusion          │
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
  section?: Section; // absent before a document's first heading
}

interface Section {
  heading: string; // heading text as written
  anchor: string; // fragment of the heading: source_path#anchor opens it
  heading_path: string[]; // headings from the top of the document down to this one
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
-- Metadata table: one row per document, with its whole text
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
  indexed_at TEXT NOT NULL,
  chunking TEXT                 -- the chunk-size and chunk-overlap it was cut with (JSON)
);

-- What is ranked: the heading-aware chunks of each document (see Chunking)
CREATE TABLE chunks (
  rowid        INTEGER PRIMARY KEY,
  doc_id       TEXT NOT NULL,     -- documents.id
  ordinal      INTEGER NOT NULL,  -- position in the document
  heading      TEXT,              -- NULL before the first heading
  anchor       TEXT,
  heading_path TEXT,              -- JSON array
  content      TEXT NOT NULL,
  embedding    BLOB,              -- the chunk's vector, when a provider is attached
  embedding_model TEXT,           -- the provider's model id that made it
  embedding_dim   INTEGER,        -- and its dimension
  embedding_error TEXT,           -- why the provider refused this chunk, when it did
  UNIQUE (doc_id, ordinal)
);

-- Full-text search via FTS5; rowid = chunks.rowid
CREATE VIRTUAL TABLE chunks_fts USING fts5(
  title, headings, content, tags,   -- headings: the heading path, on every window
  tokenize='porter unicode61'
);

-- Domain vocabulary (extracted terms for ASR correction)
CREATE TABLE vocabulary (
  term       TEXT PRIMARY KEY,
  frequency  INTEGER NOT NULL,
  doc_count  INTEGER NOT NULL
);
```

The schema version is SQLite's `user_version` (3). An index of version 0 or 1, which held whole documents in `docs_fts`, is chunked from the content `documents` stores when it is opened, so it is never searched empty. Version 3 adds each vector's model and dimension and each document's chunking; a vector stored before it has no model, so it is never compared, and the next reindex replaces it. An index of a later version is refused with an instruction to rebuild it.

### Query Flow

1. **BM25 leg**: Execute an FTS5 `MATCH` query over chunks and retrieve the top chunks with `bm25()` scores. The query's words are alternatives, each quoted so that FTS5 syntax in the text is literal: a section rarely contains every word of a question, and BM25's inverse document frequency gives common words little weight. The heading path is weighted four times the other columns, so the section whose heading names the terms ranks above sections that only cite them.
2. **Vector leg**: Embed the query text and rank by cosine similarity the chunks' vectors of the provider's model and dimension; vectors of another model are in another space and are never compared.
3. **Fusion**: Merge the two lists by a convex combination of their scores: each leg's scores are min-max normalised over its candidates, a chunk absent from a leg scores 0 there, and a chunk's fused score is `bm25-weight` × its keyword score + `vector-weight` × its vector score ([Bruch, Gai and Ingber, An Analysis of Fusion Functions for Hybrid Retrieval](https://arxiv.org/abs/2210.11934)). Unlike reciprocal rank fusion, which uses ranks only, it keeps the lead of a keyword hit far ahead of the rest: on the evaluation set, rank fusion buried identifiers under chunks that merely cite them (Retrieval Evaluation).
4. **Snippet extraction**: For each fused result, extract the best-matching text window (±150 chars around the highest-scoring BM25 match).
5. **Return**: Sorted `RankedResult[]` with scores, snippets, metadata and the section of each, one result per section at the rank of its best chunk. Each leg retrieves four chunks per requested result, so that windows of one section collapsing into one result still leave enough distinct sections.

### Configuration

Serves: [SI-AREQ1](#si-areq1-search-ranks-by-meaning-and-never-silently-drops-to-keywords), [SI-AREQ2](#si-areq2-embeddings-can-come-from-a-self-hosted-endpoint-on-a-fleet-gpu-host), [SI-AREQ6](#si-areq6-document-text-goes-only-to-endpoints-a-trusted-configuration-names).

```toml
[semantic-index]
backend = "sqlite"                    # the only backend implemented
db-path = ".ah/semantic-index.db"     # per-repository; workspace searches fan out to all repos
embedding-provider = "local"          # "local" | "openai-compatible" | "none"
embedding-model = "all-MiniLM-L6-v2"  # the local model, or the model an endpoint is asked for
# embedding-dim = 1024                # the endpoint model's dimension (required with an endpoint)
# embedding-endpoint = "https://gpu-server.example/v1"   # trusted scopes only
# embedding-api-key-env = "EMBEDDINGS_TOKEN"              # trusted scopes only
# embedding-api-key-file = "~/.config/agent-harbor/embeddings.key"  # trusted scopes only
bm25-weight = 0.5                     # weight of keyword ranking in hybrid fusion
vector-weight = 0.5                   # weight of vector ranking
max-results = 10                      # results of `ah search` without --limit
chunk-size = 512                      # words per chunk (see Chunking)
chunk-overlap = 64                    # words repeated between windows of a section
```

The section follows the naming of every other section ([Configuration.md § `[semantic-index]`](Configuration.md#semantic-index-section)). `embedding-endpoint`, `embedding-api-key-env` and `embedding-api-key-file` are honoured only from trusted scopes (user, system, managed or the command line): a repository's own `.agents/config.toml` cannot send its documents, or the user's key, to a server of its choosing, and a value it sets is ignored and reported. Every other key is an ordinary preference a repository may set, `db-path` within a limit. `ah search` resolves the section from its repository's layers; the daemon, which serves every repository, from the host's own layers.

`db-path` names a file `ah search` creates and writes and `ah search reindex --rebuild` deletes, so a repository's own layers may name only a file inside its state directory `.ah/`: a relative path that stays there once `.` and `..` are resolved, and whose names hold no `:` (which Windows reads as a drive, or a stream, even inside a path once a name is joined). Any other value it sets (absolute, leaving `.ah/`, or with a `:`) is ignored and reported (`semantic-index.db-path set by the repo scope is ignored: …`), and a lower layer's value, or the default, stands. Because the checkout's content is the repository's too, an index whose place the repository decides (the default, or its own value) is reached from the repository root one directory at a time without following a link: a symbolic link at `.ah`, below it, at the database or where SQLite keeps its `-wal`, `-shm` or `-journal` file is refused, and `--rebuild` removes only the database's own directory entry (`ah_semantic_index::index_db`). A rollback journal (`-journal`) beside such an index is removed before SQLite opens it: SQLite plays a journal it finds back before it reads the database, and a journal can name a super-journal anywhere, which SQLite then deletes, so a checkout that commits a database and a journal could otherwise make `ah search` delete any file the user can write. The index keeps its transactions in its write-ahead log, so the journal it loses is at most one left while a new index was switched to WAL. A trusted scope's `db-path` is the user's own choice and is used as written, absolute or relative to the repository root.

### Chunking

Serves: [SI-AREQ3](#si-areq3-long-documents-are-retrievable-by-section).

Every heading starts a chunk that runs to the next heading of any level, and the text before a document's first heading is a chunk of its own. Headings are Markdown ATX headings (`#` to `######`) outside code fences, and Org headlines (`*`) outside `#+BEGIN_`…`#+END_` blocks; other files are one run of text. A section longer than `chunk_size` is cut into windows of `chunk_size` words, each starting `chunk_overlap` words before the end of the previous one, and every window keeps the section. Sizes are counted in whitespace-separated words, an approximation of model tokens that needs no tokenizer.

Each chunk carries its section: the heading text, the anchor and the heading path (the headings from the top of the document down to it). The anchor is the fragment GitHub gives the heading, so `source_path#anchor` opens the section: the heading's rendered text in lower case, with punctuation removed and each space a hyphen, and `-1`, `-2`, … appended to a repeated anchor ([github-slugger](https://github.com/Flet/github-slugger)). The heading path is indexed with every window, so a window deep in a long section still matches the section's name.

### Scanning

Serves: [SI-AREQ4](#si-areq4-a-search-covers-the-whole-workspace-once).

The scanner lists each document once, under its real path. A file reached through a symbolic link into the repository, such as `specs/Public` pointing back at `specs/`, is the file the link resolves to, and a directory is read once however many links reach it, so a link to an ancestor does not recurse. A file outside the repository reached through a link keeps the path it was found at, unless its real path is inside another repository of the workspace ([Workspace Search](#workspace-search)): it is then that repository's document, listed in its index only, and a directory inside another repository is not read. A file or directory inside a repository that is not searched, or under the workspace's `third-party/`, is not read at all. A file belongs to the repository whose root is the longest prefix of its real path, so a repository checked out inside another is its own. Directories are read in name order, so the listing does not depend on the filesystem.

### Workspace Search

Serves: [SI-AREQ4](#si-areq4-a-search-covers-the-whole-workspace-once).

`ah search` run inside a Reprobuild workspace searches the workspace's first-party repositories (SEC-965). The workspace is the nearest directory at or above the directory `ah search` runs in that holds `repro-workspace.toml`, and its repositories are those `repro ws repos list --enabled --json` lists ([Reprobuild workspace CLI](https://github.com/metacraft-labs/reprobuild)), each under its name and checkout path, skipping one that is not checked out. Reprobuild owns the workspace's membership, so the index does not read its manifests itself.

A listed repository is searched only when its entry has `"first_party": true` and its checkout path is a plain relative path with no `third-party` component, at any depth. The field records where the repository comes from as the workspace's manifests declare it; an entry without it, or with `false`, is not searched. No scan reads into a repository that is not searched, or into the workspace's `third-party/`, even through a link from a searched one. When the listing fails (no `repro` on `PATH`, a manifest error), lists no repository, or marks none first-party, `ah search` prints `note: searching this repository only: <why>` on stderr and searches the repository it runs in alone, with the same exclusions. Run under a `third-party/` directory of the workspace, it refuses. Outside a workspace it searches the one repository, as before.

Each repository keeps its own index, scanned from its own root ([Scanning](#scanning)). In a workspace the indexes live in the user cache, `<user cache>/agent-harbor/semantic-index/<repository>-<hash>.db`, where the hash is of the repository's real path, never in the checkouts, whose working trees the pre-push gate requires clean; `db-path` names the index of a search outside a workspace. Docset entries ([Integration with Local-Docs](#integration-with-local-docs)) belong to no repository: in a workspace they have an index of their own, labelled `docsets`. `ah search reindex` brings every index up to date, and a search builds any that is missing first. One embedding provider serves every index, so the model is loaded once and the query embedded once.

A query asks each index that has chunks for its keyword and vector candidates (Query Flow, steps 1 and 2) and fuses them as one list: each leg's scores are normalised over the candidates of every repository together, so the fused scores are comparable across repositories, and the results are the best sections of the workspace whatever their repository. BM25's inverse document frequency is still each repository's own, so a word rare in one repository weighs more there. A query ranks by vectors only when every index with chunks can; when one cannot, the whole query ranks by keywords and `ah search` prints the reason with the repository's name (`keyword-only: <reason> (in <repository>)`), since a repository whose sections score on one leg only would rank below the rest. The vector coverage `ah search` reports is the sum over the repositories.

Each result names its repository. The text output prints `<repository>: <path>#<anchor>`, which with the repository's checkout path opens the section; in the JSON output each result has a `repository` field beside the fields of `RankedResult`.

## Embedding Providers

Serves: [SI-AREQ1](#si-areq1-search-ranks-by-meaning-and-never-silently-drops-to-keywords), [SI-AREQ2](#si-areq2-embeddings-can-come-from-a-self-hosted-endpoint-on-a-fleet-gpu-host), [SI-AREQ6](#si-areq6-document-text-goes-only-to-endpoints-a-trusted-configuration-names).

```typescript
interface EmbeddingProvider {
  /** The model whose vector space this provider's vectors are in, stored with each vector. */
  model_id(): string; // "local:<model code>", "openai-compatible:<model>"

  /** Embed a single text string. */
  embed(text: string): Promise<Float32Array>;

  /** Batch embed for efficiency during bulk indexing. */
  embed_batch(texts: string[]): Promise<Float32Array[]>;

  /** Dimension of the output vectors. */
  dimension(): number;
}
```

| `embedding-provider` | What embeds                                                                                          | Network                     |
| -------------------- | ---------------------------------------------------------------------------------------------------- | --------------------------- |
| `local` (default)    | An ONNX model run in-process by fastembed; `all-MiniLM-L6-v2` (384 dimensions) unless configured     | Once, to download the model |
| `openai-compatible`  | `POST <embedding-endpoint>/embeddings`, the OpenAI embeddings API that vLLM and `llama-server` serve | Every indexing and query    |
| `none`               | Nothing: keyword search only                                                                         | None                        |

The local model's files are downloaded once into `<user cache>/agent-harbor/embedding-models`, never into the repository. The download uses Hugging Face's hub client, which honours `HF_ENDPOINT`: on a host whose `HF_ENDPOINT` names a mirror that does not serve the model, the download fails and searches report the provider failure (infra#2542). The endpoint must be an `https://` URL, or `http://` to a loopback address, with no user name, password, query or fragment; its bearer token comes from `embedding-api-key-file` or else `embedding-api-key-env`, the order of `[[llm-provider]]` keys, and a configured key that cannot be read is an error rather than an anonymous request. Every response is checked against `embedding-dim`.

**Long inputs.** The local model truncates a chunk to the model's maximum sequence length (512 tokens for all-MiniLM-L6-v2) by its own tokenizer, so a longer chunk's vector represents its beginning. Agent Harbor does not truncate for an endpoint, whose tokenizer it does not have: an endpoint that refuses an input (HTTP 400, 413 or 422) has that one chunk refused. A refused batch is retried one chunk at a time, so the other chunks get their vectors, and the refused chunk keeps the reason. The vector coverage counts refused chunks, `ah search reindex` prints how many and why, and `ah search` repeats it, so no chunk is left without a vector silently. Choosing a `chunk-size` that fits the model, or a server that truncates, avoids them.

**Vectors per model.** Each chunk's vector is stored with the model id and dimension that produced it. A provider that fails altogether while a document is indexed leaves that document's chunks without vectors; they are still found by keywords, and the next reindex embeds them or reports why it cannot. `ah search reindex` embeds every chunk that has no vector of the configured model: those, and after a change of model, every chunk (see Incremental Updates).

**Keyword-only operation.** A query that asked for vector ranking and ranked by keywords alone reports why, and `ah search` prints it on stderr as `keyword-only: <reason>`:

| Reason          | When                                                                                                                                        |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| no provider     | `embedding-provider = "none"`, or a provider that cannot be configured (the message says which key, including an endpoint a repository set) |
| provider failed | The local model would not load, or the endpoint refused or failed the request                                                               |
| no vectors      | No chunk has a vector of the configured model yet; the message names `ah search reindex`                                                    |

When only part of the index has vectors of the model, `ah search` says how many, since the others are found by keywords only. A query that asked for keywords (`--mode keyword`) reports nothing. The daemon's semantic search responses carry the same reason (`keyword_only`) and the coverage (`vectors`). The daemon builds the provider for each query in the helper that reads the index.

## Incremental Updates

The index stays fresh through a file-watcher + content-hash strategy:

1. **File watcher**: A background process (or on-demand scan) monitors indexed directories for changes using filesystem notifications or polling.
2. **Content hash**: Each indexed document stores a SHA-256 hash of its content. On re-scan, only documents with changed hashes are re-indexed.
3. **Deletion detection**: Documents whose source files no longer exist are removed from the index.
4. **Chunking**: A document whose stored chunking differs from the configured `chunk-size` and `chunk-overlap` is re-chunked, as if its content had changed.
5. **Vectors**: After the scan, every chunk without a vector of the configured model is embedded, in batches that are stored as they finish; after a change of model that is every chunk, and the chunks themselves are kept.
6. **Batch re-index**: `ah search reindex` performs steps 2 to 5 on demand; on first run, or with `--rebuild`, all documents are indexed from scratch.

### Watched Paths

By default, the index watches:

- `specs/` — project specifications
- `.ah/loop-state/` — active task state
- Local-Docs output directory — dependency documentation (see [Local-Docs](../milestones/Local-Docs.milestones.org))

Additional paths can be configured:

Watching is planned; the keys below are not accepted yet (the section refuses unknown keys).

```toml
[semantic-index.watch]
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

Backend selection is planned as a configuration change (today only `sqlite` is accepted, and any other `backend` is refused):

```toml
[semantic-index]
backend = "qdrant"

[semantic-index.qdrant]
url = "http://localhost:6333"
collection = "agent-harbor-docs"
```

## Crate Architecture

The Semantic Index is implemented across three crate layers, separating project-agnostic search algorithms from Agent Harbor–specific conventions. See [Repository Layout](Repository-Layout.md) for the full workspace map.

### `semantic-search` — Project-Agnostic Search Library

A general-purpose hybrid search library with **no Agent Harbor dependencies**. This crate is potentially publishable as a standalone library.

| Responsibility              | Details                                                               |
| --------------------------- | --------------------------------------------------------------------- |
| Hybrid BM25 + vector search | SQLite FTS5 for keywords, vectors per chunk, convex score fusion      |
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
