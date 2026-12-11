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
//! ah-inference-node [--config <file>] serve [--external-engines] # the control API (and the engines)
//! ah-inference-node [--config <file>] run-engine <name>          # prepare, then exec one engine
//! ah-inference-node [--config <file>] engine-command <name>      # print an engine's command as JSON
//! ah-inference-node [--config <file>] healthcheck                # exit 0 when /health answers 200
//! ```
//!
//! `serve` runs the engines itself (the Docker image). With
//! `--external-engines`, systemd runs each engine as its own unit through
//! `run-engine` (the NixOS module), and `serve` only watches them.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use ah_inference_node::catalog::{Catalog, ModelEntry};
use ah_inference_node::config::{ConfigFile, NodeConfig};
use ah_inference_node::gpu::GpuTool;
use ah_inference_node::models::{ModelManager, ModelState};
use ah_inference_node::server::{AppState, router};
use ah_inference_node::supervisor::{self, Supervisor, engine_name};
use ah_logging::{CliLogLevel, CliLoggingArgs};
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
    /// The standard `--log-level`, `--log-format`, `--log-dir` and
    /// `--log-file` flags (specs/Logging-Guidelines.md § Required CLI
    /// Parameters). Unlike `--config` they precede the subcommand.
    #[command(flatten)]
    logging: CliLoggingArgs,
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
    /// Serve the control API, and run the engines unless systemd runs them.
    Serve {
        /// systemd runs each engine (`run-engine`); only watch their health.
        #[arg(long)]
        external_engines: bool,
    },
    /// Prepare one engine (model, lease, GPU check), then exec it in place.
    RunEngine { name: String },
    /// Print one engine's launch command as JSON, without starting it.
    #[command(name = "engine-command")]
    EngineLaunch { name: String },
    /// Exit 0 when the node's /health answers 200 (a container health check).
    Healthcheck,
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
    let cli = Cli::parse();
    // Logging goes through ah_logging, whose writer scrubs credentials from
    // every record (FOBS-AREQ4): an upstream's error echoing a token cannot
    // reach the journal through the log. Default INFO on stderr, as for the
    // other servers (specs/Logging-Guidelines.md § Default Values by Binary
    // Type); `--log-file`/`--log-dir` write a file instead.
    let _logging_guard = match cli.logging.clone().init_with_default_level(
        "ah-inference-node",
        false,
        CliLogLevel::Info,
    ) {
        Ok(guard) => guard,
        Err(e) => {
            note(format_args!(
                "ah-inference-node: cannot initialise logging: {e:#}"
            ));
            return ExitCode::FAILURE;
        }
    };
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
        Command::Serve { external_engines } => serve(&cli.config, external_engines).await,
        Command::RunEngine { name } => run_engine(&cli.config, &name).await,
        Command::EngineLaunch { name } => engine_command(&cli.config, &name),
        Command::Healthcheck => healthcheck(&cli.config).await,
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

fn load(config: &std::path::Path) -> Result<(NodeConfig, Catalog)> {
    let (file, catalog) =
        ConfigFile::load(config).with_context(|| format!("reading {}", config.display()))?;
    Ok((file.node, catalog))
}

/// Reads the bearer key, if the configuration names a key file. A key file
/// that is named but unreadable or empty is an error, never "no key".
fn read_key(node: &NodeConfig) -> Result<Option<String>> {
    let Some(path) = &node.api_key_file else {
        return Ok(None);
    };
    let key = std::fs::read_to_string(path)
        .with_context(|| format!("reading the key file {}", path.display()))?;
    let key = key.trim().to_string();
    if key.is_empty() {
        bail!("the key file {} is empty", path.display());
    }
    Ok(Some(key))
}

fn find_engine<'a>(
    node: &'a NodeConfig,
    name: &str,
) -> Result<&'a ah_inference_node::config::EngineConfig> {
    node.engines.iter().find(|e| engine_name(e) == name).with_context(|| {
        let names: Vec<String> = node.engines.iter().map(engine_name).collect();
        format!(
            "no engine is named {name:?} (configured: {})",
            names.join(", ")
        )
    })
}

async fn serve(config: &std::path::Path, external_engines: bool) -> Result<()> {
    let (node, catalog) = load(config)?;
    let key = read_key(&node)?.map(Arc::new);
    let node = Arc::new(node);
    let catalog = Arc::new(catalog);
    let manager = ModelManager::new(&node.models_dir, node.mirror.clone())?;
    let gpu_tool = GpuTool::default();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let statuses;
    let engines_task;
    if external_engines {
        statuses = Arc::new(tokio::sync::RwLock::new(supervisor::initial_statuses(
            &node, &catalog,
        )));
        engines_task = tokio::spawn(supervisor::watch_external(
            node.clone(),
            catalog.clone(),
            statuses.clone(),
            shutdown_rx.clone(),
        ));
    } else {
        let sup = Arc::new(Supervisor::new(
            node.clone(),
            catalog.clone(),
            manager.clone(),
            gpu_tool.clone(),
        ));
        statuses = sup.statuses();
        engines_task = tokio::spawn(sup.run(shutdown_rx.clone()));
    }
    let state = AppState {
        node: node.clone(),
        catalog,
        manager,
        gpu_tool,
        statuses,
        key: key.clone(),
        http: reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).build()?,
    };
    // The key-checking fronts, for engines without key support (IN-AREQ9).
    if let Some(key) = &key {
        for cfg in node.engines.iter().filter(|e| ah_inference_node::front::needs_front(&node, e)) {
            let Some(internal) = ah_inference_node::front::internal_port(cfg) else {
                bail!(
                    "engine {}: port {} leaves no room for its internal port",
                    cfg.engine,
                    cfg.port
                );
            };
            let fut = ah_inference_node::front::run_front(
                node.listen.clone(),
                cfg.port,
                internal,
                key.clone(),
                shutdown_rx.clone(),
            );
            let engine = cfg.engine.clone();
            tokio::spawn(async move {
                if let Err(e) = fut.await {
                    tracing::error!(%engine, error = %e, "the key-checking front stopped");
                }
            });
        }
    }
    let addr = format!("{}:{}", node.listen, node.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("listening on {addr}"))?;
    tracing::info!(%addr, external_engines, "inference node control API listening");
    let mut rx = shutdown_rx.clone();
    let server = axum::serve(listener, router(state)).with_graceful_shutdown(async move {
        let _ = rx.wait_for(|stop| *stop).await;
    });
    let signals = async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        tracing::info!("stopping: shutting the engines down");
        let _ = shutdown_tx.send(true);
    };
    tokio::spawn(signals);
    server.await.context("the control API failed")?;
    // The engines stop on the same signal; wait for them to be stopped.
    let _ = engines_task.await;
    Ok(())
}

async fn run_engine(config: &std::path::Path, name: &str) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let (node, catalog) = load(config)?;
    let cfg = find_engine(&node, name)?.clone();
    let manager = ModelManager::new(&node.models_dir, node.mirror.clone())?;
    let prepared = supervisor::prepare(&node, &catalog, &manager, &GpuTool::default(), &cfg, &[])
        .await
        .with_context(|| format!("engine {name} cannot start"))?;
    for lease in std::iter::once(&prepared.lease).chain(&prepared.extra_leases) {
        lease.keep_across_exec().context("keeping the model leases across exec")?;
    }
    tracing::info!(engine = %name, settings = %prepared.settings_digest, "exec-ing the engine");
    // exec replaces the process and runs no destructors: write the records
    // still queued for a log file first.
    ah_logging::flush_before_exit();
    // exec only returns on failure.
    let err = std::process::Command::new(&prepared.launch.program)
        .args(&prepared.launch.args)
        .envs(&prepared.launch.env)
        .exec();
    Err(anyhow::Error::new(err).context(format!("exec {}", prepared.launch.program.display())))
}

fn engine_command(config: &std::path::Path, name: &str) -> Result<()> {
    let (node, catalog) = load(config)?;
    let cfg = find_engine(&node, name)?;
    let model = catalog.get(&cfg.model).context("the engine's model is not in the catalog")?;
    let program = node.programs.get(&cfg.engine).map(PathBuf::as_path);
    let extra_entries = cfg
        .extra_models
        .iter()
        .map(|id| catalog.get(id).context("an extra model is not in the catalog"))
        .collect::<Result<Vec<_>>>()?;
    let extra_dirs: Vec<PathBuf> =
        extra_entries.iter().map(|m| node.models_dir.join(&m.id)).collect();
    let extras: Vec<_> =
        extra_entries.iter().zip(&extra_dirs).map(|(m, d)| (*m, d.as_path())).collect();
    let launch = ah_inference_node::engines::launch_with_extras(
        cfg,
        model,
        &node.models_dir.join(&model.id),
        &extras,
        &node.listen,
        program,
    )?;
    say(serde_json::to_string_pretty(&launch)?);
    Ok(())
}

async fn healthcheck(config: &std::path::Path) -> Result<()> {
    let (node, _) = load(config)?;
    let key = read_key(&node)?;
    let mut req = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()?
        .get(format!("http://127.0.0.1:{}/health", node.port));
    if let Some(key) = key {
        req = req.bearer_auth(key);
    }
    let status = req.send().await.context("the control API does not answer")?.status();
    if !status.is_success() {
        bail!("/health answered {status}");
    }
    Ok(())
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
            // `process::exit` runs no destructors: write the queued records.
            ah_logging::flush_before_exit();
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
