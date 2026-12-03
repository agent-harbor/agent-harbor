// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search` — Unified semantic search over project documentation, and
//! with `--sessions` over the sessions a server holds
//! ([`crate::session_search_cmd`]).
//!
//! Documentation search ranks with the embedding provider of the
//! `[semantic-index]` configuration (`specs/Semantic-Index.md` §
//! Configuration): the local model unless configured otherwise, and an
//! endpoint only when a trusted scope names it (SI-AREQ6). Whenever it ranks
//! by keywords alone although vectors were asked for, it says so on stderr,
//! with the reason (SI-AREQ1).

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
use ah_semantic_index::settings::{ProcessSecrets, SearchSettings};
use ah_semantic_index::{
    DocType, QueryOptions, QueryReport, RankedResult, SearchMode, SemanticIndex,
    SqliteSemanticIndex,
    scanner::{ScannerConfig, scan_documents},
};
use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::ConfigResult;
use crate::rest_cli::RestTargetArgs;
use crate::session_search_cmd::{
    SessionOutput, SessionSearchExit, SessionSearchRequest, SessionView, run_session_search,
};

#[derive(Args)]
pub struct SearchArgs {
    #[command(subcommand)]
    pub command: Option<SearchCommands>,

    /// Search query (when no subcommand is given)
    #[arg(trailing_var_arg = true, num_args = 1..)]
    pub query: Vec<String>,

    /// Search only specification files
    #[arg(long)]
    pub specs: bool,

    /// Search only dependency documentation
    #[arg(long)]
    pub docs: bool,

    /// Search only code documentation
    #[arg(long)]
    pub code: bool,

    /// Search only agent memory files
    #[arg(long)]
    pub memory: bool,

    /// Search the sessions a server holds (recorded and imported), instead
    /// of documentation: the server `--server` names, else this machine's
    /// daemon (Federated-Session-Search.md §8.1).
    #[arg(long)]
    pub sessions: bool,

    /// With `--sessions`: only sessions of this agent (`claude-code`,
    /// `codex`, …). A shorthand for the operator `agent:<AGENT>`, which is
    /// appended to the query.
    #[arg(long, value_name = "AGENT", requires = "sessions")]
    pub agent: Option<String>,

    /// With `--sessions`: print only the number of hits (at most `--limit`,
    /// which defaults to the hub's maximum of 100 here).
    #[arg(long, requires = "sessions", conflicts_with = "ids_only")]
    pub count: bool,

    /// With `--sessions`: print only the session id of each hit, one per
    /// line.
    #[arg(long = "ids-only", requires = "sessions")]
    pub ids_only: bool,

    /// Print the session-search query language (its keys, from the key
    /// catalogue, and examples) and what the hub serves of it today.
    #[arg(long = "help-query")]
    pub help_query: bool,

    /// The server a `--sessions` search asks.
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Search mode: keyword and vector ranking fused (`hybrid`), or keywords
    /// alone
    #[arg(long, value_enum, default_value = "hybrid")]
    pub mode: SearchModeArg,

    /// Maximum number of results (default: `[semantic-index] max-results`,
    /// else 10)
    #[arg(long)]
    pub limit: Option<usize>,

    /// Output format. With `--sessions`, `json` and `jsonl` are the
    /// versioned machine-readable forms of `specs/CLI/search.md`, and the
    /// exit status is 0 with hits, 3 with none, 2 for a refused query and 1
    /// for a failed request.
    #[arg(long, value_enum, default_value = "text")]
    pub format: OutputFormat,
}

#[derive(Subcommand)]
pub enum SearchCommands {
    /// Bring the semantic index up to date: re-index changed documents,
    /// remove deleted ones, and embed chunks that have no vector of the
    /// configured model
    Reindex {
        /// Show index statistics after reindex
        #[arg(long)]
        stats: bool,
        /// Start from an empty index
        #[arg(long)]
        rebuild: bool,
    },
    /// Show cross-references for a file
    Refs {
        /// File path to analyze
        file: String,
    },
    /// Find unreferenced documents
    Orphans,
}

#[derive(Clone, ValueEnum)]
pub enum SearchModeArg {
    Hybrid,
    Keyword,
}

#[derive(Clone, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable; for `--sessions` the same table as `table`.
    Text,
    /// One row per hit (`--sessions`); for documents the same as `text`.
    Table,
    Json,
    /// One JSON object per line: for `--sessions` one per hit and a summary
    /// last; for documents one per result.
    Jsonl,
}

/// The `[semantic-index]` settings of `config`: every layer's section, lowest
/// precedence first with its trust tier, through the policy floor that keeps
/// the endpoint and its key to trusted scopes.
///
/// # Errors
///
/// A layer's section is malformed, or a key outside the provider is invalid
/// ([`SearchSettings::from_config`]).
pub fn search_settings(config: &ConfigResult) -> anyhow::Result<SearchSettings> {
    let layers = config
        .effective
        .layers()
        .iter()
        .filter_map(|view| {
            SemanticIndexLayer::from_layer_document(view.scope.clone(), &view.document).transpose()
        })
        .collect::<Result<Vec<_>, _>>()
        .context("reading the [semantic-index] configuration")?;
    let resolved = resolve_semantic_index(&layers, &config.provenance.enforced);
    Ok(SearchSettings::from_config(&resolved, &ProcessSecrets)?)
}

/// Execute the search command.
pub async fn run(args: &SearchArgs, repo_root: &Path, config: &ConfigResult) -> anyhow::Result<()> {
    if args.help_query {
        print!("{}", session_query_help());
        return Ok(());
    }
    if args.sessions {
        if args.command.is_some() || args.query.is_empty() {
            return Err(SessionSearchExit {
                status: crate::session_search_cmd::EXIT_USAGE,
                message: Some(
                    "Usage: ah search --sessions [--server <NAME>] <QUERY> (ah search --help-query for the language)"
                        .to_string(),
                ),
            }
            .into());
        }
        let output = match args.format {
            OutputFormat::Json => SessionOutput::Json,
            OutputFormat::Jsonl => SessionOutput::Jsonl,
            OutputFormat::Text | OutputFormat::Table => SessionOutput::Table,
        };
        let view = if args.count {
            SessionView::Count
        } else if args.ids_only {
            SessionView::Ids
        } else {
            SessionView::Hits
        };
        // A count asks for as many hits as the hub returns, unless a limit
        // is given: it counts what one request returns.
        let default_limit = if args.count {
            ah_rest_api_contract::SESSION_SEARCH_MAX_LIMIT
        } else {
            ah_semantic_index::settings::DEFAULT_MAX_RESULTS
        };
        let query = args.query.join(" ");
        return run_session_search(
            &args.rest,
            &config.config,
            &SessionSearchRequest {
                query: &query,
                agent: args.agent.as_deref(),
                limit: args.limit.unwrap_or(default_limit),
                output,
                view,
            },
        )
        .await;
    }
    let settings = search_settings(config)?;
    for line in &settings.ignored {
        eprintln!("warning: {line}");
    }
    match &args.command {
        Some(SearchCommands::Reindex { stats, rebuild }) => {
            run_reindex(repo_root, &settings, *stats, *rebuild).await
        }
        Some(SearchCommands::Refs { .. }) => {
            eprintln!("ah search refs: not yet implemented");
            Ok(())
        }
        Some(SearchCommands::Orphans) => {
            eprintln!("ah search orphans: not yet implemented");
            Ok(())
        }
        None => {
            if args.query.is_empty() {
                anyhow::bail!("Usage: ah search <QUERY>\n       ah search reindex");
            }
            let query = args.query.join(" ");
            run_search(args, &query, repo_root, &settings).await
        }
    }
}

/// The index of `repo_root`, opened with `settings`: its chunking, fusion
/// weights and provider. A provider that cannot be built is returned as the
/// reason instead, and the index works by keywords.
async fn open_index(
    repo_root: &Path,
    settings: &SearchSettings,
) -> anyhow::Result<(SqliteSemanticIndex, Option<String>)> {
    let db_path = repo_root.join(&settings.db_path);
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut index = SqliteSemanticIndex::open(&db_path)
        .await?
        .with_chunking(settings.chunking)?
        .with_fusion_weights(settings.fusion)?;
    let mut unavailable = settings.embedding_unavailable.clone();
    if let Some(embedding) = &settings.embedding {
        match embedding.build() {
            Ok(provider) => index = index.with_embeddings(provider),
            Err(e) => unavailable = Some(format!("the embedding provider could not start: {e}")),
        }
    }
    Ok((index, unavailable))
}

async fn run_reindex(
    repo_root: &Path,
    settings: &SearchSettings,
    show_stats: bool,
    rebuild: bool,
) -> anyhow::Result<()> {
    let db_path = repo_root.join(&settings.db_path);
    if rebuild && db_path.exists() {
        std::fs::remove_file(&db_path)?;
    }
    let (index, unavailable) = open_index(repo_root, settings).await?;
    if let Some(why) = &unavailable {
        eprintln!("keyword-only: {why}");
    }

    // Re-index what changed (content or chunking), and drop what is gone.
    let docs = scan_documents(&ScannerConfig::new(repo_root));
    let mut changed = 0;
    for doc in &docs {
        changed += usize::from(index.update(&doc.meta, &doc.content).await?);
    }
    let present: HashSet<&str> = docs.iter().map(|d| d.meta.id.as_str()).collect();
    let mut removed = 0;
    for id in index.document_ids()? {
        // Docset entries are not files of the scan; they are re-ingested below.
        if !present.contains(id.as_str()) && !id.starts_with("docset:") {
            index.remove(&id).await?;
            removed += 1;
        }
    }
    eprintln!(
        "Indexed {} documents ({changed} changed, {removed} removed).",
        docs.len()
    );

    // Ingest docsets from DASHT_DOCSETS_DIR
    if let Ok(docsets_dir) = std::env::var("DASHT_DOCSETS_DIR") {
        let docsets_path = PathBuf::from(&docsets_dir);
        if docsets_path.is_dir() {
            eprintln!("Ingesting docsets from {}...", docsets_path.display());
            let count =
                ah_semantic_index::docset_ingester::ingest_all_docsets(&index, &docsets_path)
                    .await?;
            eprintln!("Ingested {count} docset entries.");
        }
    }

    // Chunks without a vector of the configured model: new or changed text
    // whose embedding failed, every chunk after a change of model, and chunks
    // the provider refused before.
    if let Some(model) = index.embedding_model().map(str::to_string) {
        match index.refresh_embeddings() {
            Ok(report) => {
                if report.embedded > 0 {
                    eprintln!("Embedded {} chunks with {model}.", report.embedded);
                }
                if report.rejected > 0 {
                    eprintln!(
                        "warning: {model} refused {} chunks, which are found by keywords only: {}",
                        report.rejected,
                        report.rejection.as_deref().unwrap_or("no reason given")
                    );
                }
            }
            Err(e) => eprintln!("keyword-only: the embedding provider failed: {e}"),
        }
    }

    if show_stats {
        let count = index.document_count().await?;
        let vocab = index.vocabulary().await?;
        eprintln!("Index statistics:");
        eprintln!("  Documents: {count}");
        eprintln!("  Vocabulary terms: {}", vocab.len());
        if let Some(coverage) = index.vector_coverage()? {
            eprintln!(
                "  Vectors: {} of {} chunks ({})",
                coverage.embedded, coverage.chunks, coverage.model
            );
        }
    }

    eprintln!("Done.");
    Ok(())
}

async fn run_search(
    args: &SearchArgs,
    query: &str,
    repo_root: &Path,
    settings: &SearchSettings,
) -> anyhow::Result<()> {
    // Auto-index if database doesn't exist
    if !repo_root.join(&settings.db_path).exists() {
        eprintln!("Index not found. Building index...");
        run_reindex(repo_root, settings, false, false).await?;
    }

    let (index, unavailable) = open_index(repo_root, settings).await?;

    // Build query options
    let mut doc_types = Vec::new();
    if args.specs {
        doc_types.push(DocType::Spec);
    }
    if args.docs {
        doc_types.push(DocType::DependencyDoc);
    }
    if args.code {
        doc_types.push(DocType::CodeDoc);
    }
    if args.memory {
        doc_types.push(DocType::Memory);
    }

    let mode = match args.mode {
        SearchModeArg::Hybrid => SearchMode::Hybrid,
        SearchModeArg::Keyword => SearchMode::Keyword,
    };
    let options = QueryOptions {
        doc_types: if doc_types.is_empty() {
            None
        } else {
            Some(doc_types)
        },
        limit: Some(args.limit.unwrap_or(settings.max_results)),
        mode,
        ..Default::default()
    };

    let report = index.query_with_report(query, &options).await?;
    if let Some(notice) = keyword_only_notice(&report, unavailable.as_deref(), mode) {
        eprintln!("{notice}");
    }

    match args.format {
        OutputFormat::Text | OutputFormat::Table => print_text_results(&report.results, query),
        OutputFormat::Json => print_json_results(&report.results)?,
        OutputFormat::Jsonl => {
            for result in &report.results {
                println!("{}", serde_json::to_string(result)?);
            }
        }
    }

    Ok(())
}

/// What `ah search` prints on stderr about how the results were ranked: why
/// they are keyword-only (a configuration problem or a provider that could not
/// start, before what the query itself reports), or that only part of the
/// index has vectors of the model. `None` when vectors ranked everything, or
/// when keywords were asked for.
pub fn keyword_only_notice(
    report: &QueryReport,
    unavailable: Option<&str>,
    mode: SearchMode,
) -> Option<String> {
    if mode == SearchMode::Keyword {
        return None;
    }
    if let Some(why) = unavailable {
        return Some(format!("keyword-only: {why}"));
    }
    if let Some(reason) = &report.keyword_only {
        return Some(reason.to_string());
    }
    let vectors = report.vectors.as_ref().filter(|v| v.is_partial())?;
    let mut note = format!(
        "note: {} of {} chunks have vectors of {}; the others are found by keywords only",
        vectors.embedded, vectors.chunks, vectors.model
    );
    if vectors.rejected > 0 {
        note.push_str(&format!(
            " ({} were refused by the provider: {})",
            vectors.rejected,
            vectors.rejection.as_deref().unwrap_or("no reason given")
        ));
    }
    if vectors.embedded + vectors.rejected < vectors.chunks {
        note.push_str("; run `ah search reindex` to embed the rest");
    }
    Some(note)
}

/// What `ah search --help-query` prints: the language, generated from the
/// key catalogue ([`ah_search_query::help::language_help`]), then what
/// today's hub serves of it ([`crate::session_search_query::SEARCH_ENDPOINT`])
/// and how the CLI reports a query.
pub fn session_query_help() -> String {
    use crate::session_search_query::SEARCH_ENDPOINT;
    let mut out = ah_search_query::help::language_help();
    let served: Vec<String> =
        SEARCH_ENDPOINT.filter_keys.iter().map(|key| format!("{key}:")).collect();
    out.push_str(&format!(
        "\nSERVED BY THE HUB TODAY (ah search --sessions)\n  \
         Plain words and URLs, and {} with one value. Every other operator parses, but the\n  \
         command refuses it (not_served, exit 2) until the hub reads the language;\n  \
         it is never dropped or filtered on this side. ah session show --around\n  \
         takes plain words.\n",
        served.join(", ")
    ));
    out.push_str(
        "\nERRORS\n  \
         A refused query is printed with a caret under each operator at fault\n  \
         (--format json|jsonl: an object with code, operator, position, start,\n  \
         end, message; positions count characters from 0). The hub is not asked.\n\n\
         FLAGS\n  \
         --agent <a> is agent:<a>. --count, --ids-only, --format table|json|jsonl.\n  \
         Exit status: 0 hits, 3 no hits, 2 refused query, 1 failed request.\n",
    );
    out
}

fn print_text_results(results: &[RankedResult], query: &str) {
    if results.is_empty() {
        eprintln!("No results found for: {query}");
        return;
    }

    for (i, result) in results.iter().enumerate() {
        // `path#anchor` for a section (SI-AREQ3), so the line opens it.
        println!(
            "{}. {} ({:.0}%) [{}]",
            i + 1,
            result.location(),
            result.score * 100.0,
            format!("{:?}", result.document.doc_type).to_lowercase(),
        );
        println!("   {}", result.document.title);
        if !result.snippet.is_empty() {
            // Indent snippet lines
            for line in result.snippet.lines().take(3) {
                println!("   > {line}");
            }
        }
        println!();
    }
}

fn print_json_results(results: &[RankedResult]) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(results)?);
    Ok(())
}
