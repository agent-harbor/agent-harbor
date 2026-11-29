// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search` — Unified semantic search over project documentation, and
//! with `--sessions` over the sessions a server holds
//! ([`crate::session_search_cmd`]).

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_semantic_index::{
    DocType, QueryOptions, RankedResult, SearchMode, SemanticIndex, SqliteSemanticIndex,
    scanner::{ScannerConfig, scan_documents},
};
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::rest_cli::RestTargetArgs;
use crate::session_search_cmd::{SessionOutput, run_session_search};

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
    /// `codex`, …).
    #[arg(long, value_name = "AGENT", requires = "sessions")]
    pub agent: Option<String>,

    /// The server a `--sessions` search asks.
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Search mode
    #[arg(long, value_enum, default_value = "keyword")]
    pub mode: SearchModeArg,

    /// Maximum number of results
    #[arg(long, default_value = "10")]
    pub limit: usize,

    /// Output format
    #[arg(long, value_enum, default_value = "text")]
    pub format: OutputFormat,
}

#[derive(Subcommand)]
pub enum SearchCommands {
    /// Rebuild the semantic index from scratch
    Reindex {
        /// Show index statistics after reindex
        #[arg(long)]
        stats: bool,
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
}

/// Resolve the index database path for the current repo.
fn index_db_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".ah/semantic-index.db")
}

/// Execute the search command.
pub async fn run(args: &SearchArgs, repo_root: &Path, config: &Config) -> anyhow::Result<()> {
    if args.sessions {
        if args.command.is_some() || args.query.is_empty() {
            anyhow::bail!("Usage: ah search --sessions [--server <NAME>] <QUERY>");
        }
        let output = match args.format {
            OutputFormat::Json => SessionOutput::Json,
            OutputFormat::Text | OutputFormat::Table => SessionOutput::Table,
        };
        return run_session_search(
            &args.rest,
            config,
            &args.query.join(" "),
            args.limit,
            args.agent.as_deref(),
            output,
        )
        .await;
    }
    match &args.command {
        Some(SearchCommands::Reindex { stats }) => run_reindex(repo_root, *stats).await,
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
            run_search(args, &query, repo_root).await
        }
    }
}

async fn run_reindex(repo_root: &Path, show_stats: bool) -> anyhow::Result<()> {
    let db_path = index_db_path(repo_root);
    eprintln!("Rebuilding semantic index...");

    // Ensure parent directory exists
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Remove existing index
    if db_path.exists() {
        std::fs::remove_file(&db_path)?;
    }

    let index = SqliteSemanticIndex::open(&db_path).await?;
    let config = ScannerConfig::new(repo_root);
    let docs = scan_documents(&config);

    eprintln!("Indexing {} documents...", docs.len());
    for doc in &docs {
        index.index_document(&doc.meta, &doc.content).await?;
    }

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

    if show_stats {
        let count = index.document_count().await?;
        let vocab = index.vocabulary().await?;
        eprintln!("Index statistics:");
        eprintln!("  Documents: {count}");
        eprintln!("  Vocabulary terms: {}", vocab.len());
    }

    eprintln!("Done.");
    Ok(())
}

async fn run_search(args: &SearchArgs, query: &str, repo_root: &Path) -> anyhow::Result<()> {
    let db_path = index_db_path(repo_root);

    // Auto-index if database doesn't exist
    if !db_path.exists() {
        eprintln!("Index not found. Building index...");
        run_reindex(repo_root, false).await?;
    }

    let index = SqliteSemanticIndex::open(&db_path).await?;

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

    let options = QueryOptions {
        doc_types: if doc_types.is_empty() {
            None
        } else {
            Some(doc_types)
        },
        limit: Some(args.limit),
        mode: match args.mode {
            SearchModeArg::Hybrid => SearchMode::Hybrid,
            SearchModeArg::Keyword => SearchMode::Keyword,
        },
        ..Default::default()
    };

    let results = index.query(query, &options).await?;

    match args.format {
        OutputFormat::Text | OutputFormat::Table => print_text_results(&results, query),
        OutputFormat::Json => print_json_results(&results)?,
    }

    Ok(())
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
