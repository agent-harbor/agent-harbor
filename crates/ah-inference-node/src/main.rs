// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-inference-node`: the inference node's command line (Inference-Node.md).
//!
//! ```text
//! ah-inference-node [--config <file>] models list [--json]
//! ah-inference-node [--config <file>] models pull [<id>...]     # default: every enabled model
//! ah-inference-node [--config <file>] models verify [<id>...]   # default: every enabled model
//! ah-inference-node [--config <file>] models prune [--dry-run]
//! ah-inference-node catalog check [<catalog.toml>]              # default: the builtin catalog
//! ```

use std::collections::BTreeSet;
use std::fmt::Display;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use ah_inference_node::catalog::{Catalog, ModelEntry};
use ah_inference_node::config::ConfigFile;
use ah_inference_node::models::{ModelManager, ModelState};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

/// The configuration the node reads when `--config` is not given.
const DEFAULT_CONFIG: &str = "/etc/ah-inference/inference-node.toml";

#[derive(Parser)]
#[command(
    name = "ah-inference-node",
    version,
    about = "The Agent Harbor inference node"
)]
struct Cli {
    /// The node's configuration file.
    #[arg(long, global = true, env = "AH_INFERENCE_NODE_CONFIG", default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage model files (IN-AREQ3).
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },
    /// Inspect a catalog.
    Catalog {
        #[command(subcommand)]
        command: CatalogCommand,
    },
}

#[derive(Subcommand)]
enum ModelsCommand {
    /// List every catalog model with its state.
    List {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Download and verify models (default: every model an engine uses).
    Pull { ids: Vec<String> },
    /// Re-hash models against the catalog (default: every model an engine uses).
    Verify { ids: Vec<String> },
    /// Remove models no configured engine uses; never one an engine holds.
    Prune {
        /// Report what would be removed without removing it.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum CatalogCommand {
    /// Validate a catalog file, or the builtin catalog.
    Check { path: Option<PathBuf> },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            note(format_args!(
                "ah-inference-node: cannot start the async runtime: {e}"
            ));
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "ah-inference-node failed");
            note(format_args!("ah-inference-node: {e:#}"));
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Catalog {
            command: CatalogCommand::Check { path },
        } => {
            let catalog = match path {
                Some(p) => Catalog::load(&p)?,
                None => Catalog::builtin()?,
            };
            let n = catalog.models().count();
            let bytes: u64 = catalog.models().map(ModelEntry::total_size).sum();
            say(format_args!(
                "catalog OK: {n} models, {}",
                human_bytes(bytes)
            ));
            Ok(())
        }
        Command::Models { command } => {
            let (config, catalog) = ConfigFile::load(&cli.config)
                .with_context(|| format!("reading {}", cli.config.display()))?;
            let node = config.node;
            let manager = ModelManager::new(&node.models_dir, node.mirror.clone())?;
            let enabled = node.enabled_models();
            match command {
                ModelsCommand::List { json } => list(&manager, &catalog, &enabled, json),
                ModelsCommand::Pull { ids } => {
                    for entry in select(&catalog, &ids, &enabled)? {
                        // Redraw the progress line about every 1% of the model,
                        // and only on a terminal (a log gets the final line only).
                        let label = entry.id.clone();
                        let on_terminal = std::io::IsTerminal::is_terminal(&std::io::stderr());
                        let last = std::sync::atomic::AtomicU64::new(0);
                        let progress = move |have: u64, total: u64| {
                            let step = (total / 100).max(1);
                            let prev = last.load(std::sync::atomic::Ordering::Relaxed);
                            if on_terminal && (have >= prev + step || have == total) {
                                last.store(have, std::sync::atomic::Ordering::Relaxed);
                                progress_line(format_args!(
                                    "\r{label}: {} / {}   ",
                                    human_bytes(have),
                                    human_bytes(total)
                                ));
                            }
                        };
                        manager.pull(entry, &progress).await?;
                        note(format_args!(
                            "\r{}: verified ({})",
                            entry.id,
                            human_bytes(entry.total_size())
                        ));
                    }
                    Ok(())
                }
                ModelsCommand::Verify { ids } => {
                    let mut failed = false;
                    for entry in select(&catalog, &ids, &enabled)? {
                        match manager.verify(entry) {
                            Ok(()) => say(format_args!("{}: verified", entry.id)),
                            Err(e) => {
                                failed = true;
                                say(format_args!("{}: {e}", entry.id));
                            }
                        }
                    }
                    if failed {
                        bail!("at least one model failed verification");
                    }
                    Ok(())
                }
                ModelsCommand::Prune { dry_run } => {
                    let report = manager.prune(&enabled, dry_run)?;
                    let verb = if dry_run { "would remove" } else { "removed" };
                    for (id, size) in &report.removed {
                        say(format_args!("{verb} {id} ({})", human_bytes(*size)));
                    }
                    for id in &report.busy {
                        say(format_args!("kept {id}: an engine or a pull holds it"));
                    }
                    Ok(())
                }
            }
        }
    }
}

/// The models named on the command line, or every enabled one.
fn select<'a>(
    catalog: &'a Catalog,
    ids: &[String],
    enabled: &BTreeSet<String>,
) -> Result<Vec<&'a ModelEntry>> {
    let wanted: Vec<&String> = if ids.is_empty() {
        enabled.iter().collect()
    } else {
        ids.iter().collect()
    };
    if wanted.is_empty() {
        bail!("no model named, and no configured engine uses one");
    }
    wanted
        .into_iter()
        .map(|id| catalog.get(id).with_context(|| format!("model {id:?} is not in the catalog")))
        .collect()
}

fn list(
    manager: &ModelManager,
    catalog: &Catalog,
    enabled: &BTreeSet<String>,
    json: bool,
) -> Result<()> {
    let statuses = manager.list(catalog, enabled)?;
    if json {
        say(format_args!("{}", serde_json::to_string_pretty(&statuses)?));
        return Ok(());
    }
    say(format_args!(
        "{:<34} {:<16} {:>10} {:>10}  ENABLED",
        "MODEL", "STATE", "PRESENT", "SIZE"
    ));
    for s in statuses {
        let state = match &s.state {
            ModelState::Absent => "absent".to_string(),
            ModelState::Downloading => "downloading".to_string(),
            ModelState::Verified => "verified".to_string(),
            ModelState::DigestMismatch { file } => format!("digest-mismatch ({file})"),
            ModelState::InUse => "in-use".to_string(),
        };
        say(format_args!(
            "{:<34} {:<16} {:>10} {:>10}  {}",
            s.id,
            state,
            human_bytes(s.bytes_present),
            human_bytes(s.size),
            if s.enabled { "yes" } else { "" }
        ));
    }
    Ok(())
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Writes a line of command output to stdout. A failed write (a closed
/// terminal) is not a panic (specs/Logging-Guidelines.md); a closed stdout
/// pipe ends the process quietly, as `SIGPIPE` would.
fn say(line: impl Display) {
    let mut out = std::io::stdout().lock();
    if let Err(e) = writeln!(out, "{line}") {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
    }
}

/// Writes a line to stderr: a complaint, or the end of a progress line.
fn note(line: impl Display) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

/// Rewrites the current progress line on stderr.
fn progress_line(line: impl Display) {
    let mut err = std::io::stderr().lock();
    let _ = write!(err, "{line}");
    let _ = err.flush();
}
