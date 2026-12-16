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
//!
//! Inside a Reprobuild workspace it searches every repository of the
//! workspace with one query, and names the repository of each result
//! (SI-AREQ4, `specs/Semantic-Index.md` § Workspace Search).

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_config_types::semantic_index::{SemanticIndexLayer, resolve_semantic_index};
use ah_process_output::ReliableOutput as _;
use ah_semantic_index::index_db::IndexDb;
use ah_semantic_index::settings::{ProcessSecrets, SearchSettings};
use ah_semantic_index::workspace::{
    Repository, WorkspaceIndex, WorkspaceReport, default_index_dir, index_file_name,
    reindex_documents, scanner_config,
};
use ah_semantic_index::{
    DocType, EmbeddingProvider, FusionMethod, QueryOptions, QueryReport, RankedResult, SearchMode,
    SemanticIndex, SqliteSemanticIndex, VectorCoverage, scanner::ScannerConfig,
};
use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
    let scope = SearchScope::of(repo_root);
    match &args.command {
        Some(SearchCommands::Reindex { stats, rebuild }) => {
            run_reindex(&scope, &settings, *stats, *rebuild).await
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
            run_search(args, &query, &scope, &settings).await
        }
    }
}

/// What a documentation search covers.
pub enum SearchScope {
    /// One repository, with its index at `db-path` under its root: inside
    /// its state directory and reached without following a link, unless a
    /// trusted scope named the path ([`SearchSettings::index_db`]).
    Repository(PathBuf),
    /// Every repository of a Reprobuild workspace, each with its index in
    /// the user cache.
    Workspace {
        root: PathBuf,
        repositories: Vec<Repository>,
    },
}

/// The file that marks the root of a Reprobuild workspace.
const WORKSPACE_MARKER: &str = "repro-workspace.toml";

impl SearchScope {
    /// The scope of a search run at `start`: the workspace of the nearest
    /// directory at or above it holding `repro-workspace.toml`, else the
    /// repository at `start`. A workspace whose repositories cannot be
    /// listed is searched as the repository at `start`, and that is said
    /// on stderr.
    pub fn of(start: &Path) -> Self {
        let Some(root) = start.ancestors().find(|dir| dir.join(WORKSPACE_MARKER).is_file()) else {
            return Self::Repository(start.to_path_buf());
        };
        match workspace_repositories(root) {
            Ok(repositories) => Self::Workspace {
                root: root.to_path_buf(),
                repositories,
            },
            Err(why) => {
                eprintln!("note: searching this repository only: {why}");
                Self::Repository(start.to_path_buf())
            }
        }
    }
}

/// The checked-out repositories of the workspace at `root`, as Reprobuild
/// lists them (`repro ws repos list --enabled --json`). Reprobuild owns the
/// workspace's membership, so its manifests are not read here.
///
/// # Errors
///
/// `repro` cannot be run or fails, its output is not the listing, or the
/// listing has no checked-out repository.
pub fn workspace_repositories(root: &Path) -> Result<Vec<Repository>, String> {
    let output = std::process::Command::new("repro")
        .args([
            "ws",
            "repos",
            "list",
            "--enabled",
            "--json",
            "--workspace-root",
        ])
        .arg(root)
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .map_err(|e| format!("cannot run `repro` to list the workspace's repositories: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`repro ws repos list` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    parse_repository_listing(&output.stdout, root)
}

/// The repositories of a `reprobuild.workspace-set-repos-list.v1` listing
/// whose checkouts exist under `root`, in its order.
///
/// # Errors
///
/// The listing is not one, or has no checked-out repository.
pub fn parse_repository_listing(json: &[u8], root: &Path) -> Result<Vec<Repository>, String> {
    #[derive(serde::Deserialize)]
    struct Listing {
        repos: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        repo: String,
        path: String,
    }
    let listing: Listing = serde_json::from_slice(json)
        .map_err(|e| format!("`repro ws repos list` printed no listing: {e}"))?;
    let repositories: Vec<Repository> = listing
        .repos
        .into_iter()
        .map(|entry| Repository {
            name: entry.repo,
            root: root.join(entry.path),
        })
        .filter(|repository| repository.root.is_dir())
        .collect();
    if repositories.is_empty() {
        return Err("the workspace lists no checked-out repository".into());
    }
    Ok(repositories)
}

/// The provider of `settings`, shared by every index of a search. A
/// provider that cannot be built is returned as the reason instead, and the
/// search works by keywords.
fn build_provider(
    settings: &SearchSettings,
) -> (Option<Arc<dyn EmbeddingProvider>>, Option<String>) {
    let mut unavailable = settings.embedding_unavailable.clone();
    let provider = settings.embedding.as_ref().and_then(|embedding| match embedding.build() {
        Ok(provider) => Some(Arc::from(provider)),
        Err(e) => {
            unavailable = Some(format!("the embedding provider could not start: {e}"));
            None
        }
    });
    (provider, unavailable)
}

/// The index `db` names, opened (and created, with its directories, when
/// missing) with `settings`' chunking and fusion and with `provider`.
async fn open_index(
    db: &IndexDb,
    settings: &SearchSettings,
    provider: Option<&Arc<dyn EmbeddingProvider>>,
) -> anyhow::Result<SqliteSemanticIndex> {
    let mut index = db
        .open()
        .await
        .with_context(|| format!("opening the index {}", db.path().display()))?
        .with_chunking(settings.chunking)?
        .with_fusion_weights(settings.fusion)?;
    if let Some(provider) = provider {
        index = index.with_shared_embeddings(provider.clone());
    }
    Ok(index)
}

/// An index of a search, and what it is the index of.
struct Member {
    /// The repository's name; `None` outside a workspace.
    label: Option<String>,
    db: IndexDb,
    /// The scan that fills it; `None` for the docsets' own index.
    scan: Option<ScannerConfig>,
}

/// The name of the index of docset entries in a workspace.
const DOCSETS_LABEL: &str = "docsets";

/// The indexes of `scope`: the repository's, or each repository's and the
/// docsets' of a workspace.
fn members(scope: &SearchScope, settings: &SearchSettings) -> Vec<Member> {
    match scope {
        SearchScope::Repository(root) => vec![Member {
            label: None,
            db: settings.index_db(root),
            scan: Some(ScannerConfig::new(root)),
        }],
        SearchScope::Workspace { root, repositories } => {
            let dir = default_index_dir();
            repositories
                .iter()
                .map(|repository| Member {
                    label: Some(repository.name.clone()),
                    db: IndexDb::at(dir.join(index_file_name(&repository.name, &repository.root))),
                    scan: Some(scanner_config(repository, repositories)),
                })
                .chain(std::iter::once(Member {
                    label: Some(DOCSETS_LABEL.into()),
                    db: IndexDb::at(dir.join(index_file_name(DOCSETS_LABEL, root))),
                    scan: None,
                }))
                .collect()
        }
    }
}

async fn run_reindex(
    scope: &SearchScope,
    settings: &SearchSettings,
    show_stats: bool,
    rebuild: bool,
) -> anyhow::Result<()> {
    let (provider, unavailable) = build_provider(settings);
    if let Some(why) = &unavailable {
        eprintln!("keyword-only: {why}");
    }
    // Outside a workspace the docsets go into the repository's index.
    let docsets_dir = std::env::var_os("DASHT_DOCSETS_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir());
    for member in members(scope, settings) {
        let prefix = member.label.as_deref().map(|l| format!("{l}: ")).unwrap_or_default();
        let is_docsets = member.scan.is_none();
        if is_docsets && docsets_dir.is_none() {
            continue;
        }
        if rebuild {
            member.db.remove()?;
        }
        let index = open_index(&member.db, settings, provider.as_ref()).await?;

        // Re-index what changed (content or chunking), and drop what is gone.
        if let Some(scan) = &member.scan {
            let summary = reindex_documents(&index, scan).await?;
            eprintln!(
                "{prefix}Indexed {} documents ({} changed, {} removed).",
                summary.documents, summary.changed, summary.removed
            );
        }
        let takes_docsets = is_docsets || matches!(scope, SearchScope::Repository(_));
        if let (true, Some(dir)) = (takes_docsets, &docsets_dir) {
            eprintln!("{prefix}Ingesting docsets from {}...", dir.display());
            let count = ah_semantic_index::docset_ingester::ingest_all_docsets(&index, dir).await?;
            eprintln!("{prefix}Ingested {count} docset entries.");
        }

        // Chunks without a vector of the configured model: new or changed
        // text whose embedding failed, every chunk after a change of model,
        // and chunks the provider refused before.
        if let Some(model) = index.embedding_model().map(str::to_string) {
            match index.refresh_embeddings() {
                Ok(report) => {
                    if report.embedded > 0 {
                        eprintln!("{prefix}Embedded {} chunks with {model}.", report.embedded);
                    }
                    if report.rejected > 0 {
                        eprintln!(
                            "warning: {prefix}{model} refused {} chunks, which are found by keywords only: {}",
                            report.rejected,
                            report.rejection.as_deref().unwrap_or("no reason given")
                        );
                    }
                }
                Err(e) => eprintln!("keyword-only: {prefix}the embedding provider failed: {e}"),
            }
        }

        if show_stats {
            let count = index.document_count().await?;
            let vocab = index.vocabulary().await?;
            eprintln!("{prefix}Index statistics:");
            eprintln!("  Index: {}", member.db.path().display());
            eprintln!("  Documents: {count}");
            eprintln!("  Vocabulary terms: {}", vocab.len());
            if let Some(coverage) = index.vector_coverage()? {
                eprintln!(
                    "  Vectors: {} of {} chunks ({})",
                    coverage.embedded, coverage.chunks, coverage.model
                );
            }
        }
    }

    eprintln!("Done.");
    Ok(())
}

async fn run_search(
    args: &SearchArgs,
    query: &str,
    scope: &SearchScope,
    settings: &SearchSettings,
) -> anyhow::Result<()> {
    // Build the indexes that do not exist yet (a reindex is incremental, so
    // the others are only checked).
    let members = members(scope, settings);
    let mut missing = false;
    for member in members.iter().filter(|m| m.scan.is_some()) {
        missing |= !member.db.exists()?;
    }
    if missing {
        eprintln!("Index not found. Building index...");
        run_reindex(scope, settings, false, false).await?;
    }
    let (provider, unavailable) = build_provider(settings);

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

    if let SearchScope::Repository(_) = scope {
        let index = open_index(&members[0].db, settings, provider.as_ref()).await?;
        let report = index.query_with_report(query, &options).await?;
        if let Some(notice) = keyword_only_notice(&report, unavailable.as_deref(), mode) {
            eprintln!("{notice}");
        }
        return match args.format {
            OutputFormat::Text | OutputFormat::Table => {
                print_text_results(report.results.iter().map(|r| (r.location(), r)), query);
                Ok(())
            }
            OutputFormat::Json => print_json(&report.results),
            OutputFormat::Jsonl => print_jsonl(&report.results),
        };
    }

    let mut indexes = vec![];
    for member in members {
        // The docsets' index exists only once docsets were ingested.
        if member.db.exists()? {
            let label = member.label.unwrap_or_default();
            indexes.push((
                label,
                open_index(&member.db, settings, provider.as_ref()).await?,
            ));
        }
    }
    let workspace = WorkspaceIndex::new(indexes, settings.fusion, FusionMethod::default());
    let report = workspace.query_with_report(query, &options)?;
    if let Some(notice) = workspace_notice(&report, unavailable.as_deref(), mode) {
        eprintln!("{notice}");
    }
    match args.format {
        OutputFormat::Text | OutputFormat::Table => {
            print_text_results(
                report.results.iter().map(|r| (r.location(), &r.result)),
                query,
            );
            Ok(())
        }
        OutputFormat::Json => print_json(&report.results),
        OutputFormat::Jsonl => print_jsonl(&report.results),
    }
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
    report.vectors.as_ref().and_then(coverage_note)
}

/// [`keyword_only_notice`] for a workspace search: the reason of each
/// repository that could not rank by vectors, which made the whole query
/// keyword-only, or else how much of the workspace has vectors.
pub fn workspace_notice(
    report: &WorkspaceReport,
    unavailable: Option<&str>,
    mode: SearchMode,
) -> Option<String> {
    if mode == SearchMode::Keyword {
        return None;
    }
    if let Some(why) = unavailable {
        return Some(format!("keyword-only: {why}"));
    }
    if !report.keyword_only.is_empty() {
        let lines: Vec<String> = report.keyword_only.iter().map(ToString::to_string).collect();
        return Some(lines.join("\n"));
    }
    report.vectors.as_ref().and_then(coverage_note)
}

/// That only part of the index has vectors of the model, when it does.
fn coverage_note(vectors: &VectorCoverage) -> Option<String> {
    if !vectors.is_partial() {
        return None;
    }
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
         it is never dropped or filtered on this side. An exclusion (-word) is refused\n  \
         too: the hub would read it as the word it excludes. ah session show --around\n  \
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

/// Each result as `<n>. <location> (<score>%) [<type>]`, its title and
/// snippet. The location is `path#anchor` of the section (SI-AREQ3), with
/// the repository in front in a workspace (SI-AREQ4).
fn print_text_results<'a>(
    results: impl ExactSizeIterator<Item = (String, &'a RankedResult)>,
    query: &str,
) {
    if results.len() == 0 {
        eprintln!("No results found for: {query}");
        return;
    }

    for (i, (location, result)) in results.enumerate() {
        println!(
            "{}. {} ({:.0}%) [{}]",
            i + 1,
            location,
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

/// The results array: [`RankedResult`]s, or in a workspace
/// [`ah_semantic_index::workspace::WorkspaceResult`]s, which add the
/// `repository`.
fn print_json<T: serde::Serialize>(results: &[T]) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(results)?);
    Ok(())
}

/// The results as JSON Lines: one compact object per line, in rank order.
fn print_jsonl<T: serde::Serialize>(results: &[T]) -> anyhow::Result<()> {
    for result in results {
        println!("{}", serde_json::to_string(result)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape `repro ws repos list --enabled --json` prints (Reprobuild
    /// 0.2.35); the integration test runs the real `repro`.
    #[test]
    fn a_listing_gives_the_checked_out_repositories_in_order() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("agent-harbor")).unwrap();
        std::fs::create_dir_all(root.path().join("third-party/codex")).unwrap();
        let json = br#"{
          "schema": "reprobuild.workspace-set-repos-list.v1",
          "workspaceRoot": "/w", "set": "",
          "repos": [
            {"repo": "agent-harbor", "path": "agent-harbor", "remote": "p", "revision": "", "enabled": true},
            {"repo": "oq", "path": "oq", "remote": "p", "revision": "", "enabled": true},
            {"repo": "codex", "path": "third-party/codex", "remote": "o", "revision": "main", "enabled": true}
          ]}"#;
        let repositories = parse_repository_listing(json, root.path()).unwrap();
        assert_eq!(
            repositories,
            vec![
                Repository {
                    name: "agent-harbor".into(),
                    root: root.path().join("agent-harbor")
                },
                Repository {
                    name: "codex".into(),
                    root: root.path().join("third-party/codex")
                },
            ],
            "`oq` is not checked out"
        );
        assert!(parse_repository_listing(br#"{"repos": []}"#, root.path()).is_err());
        assert!(parse_repository_listing(b"error: no workspace", root.path()).is_err());
    }
}
