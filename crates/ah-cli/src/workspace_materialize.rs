// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace materialize` — prepare a workspace's projects at pinned
//! commits through a registered project materializer.
//!
//! `specs/Workspace-Repositories.md` §"Project materializer protocol" and
//! `specs/CLI/workspace.md`. The command runs `describe`, `resolve` and
//! `plan` through the preparer ([`ah_project_materializer::preparer`]),
//! prints the dependency closure with the reason for each repository and the
//! grants the materialization needs, and — unless `--dry-run` — materializes
//! the authorized plan into the destination under a durable invocation key.
//!
//! Materializers are taken from the registry only: the built-in plain Git
//! adapter (served by `ah` itself, see [`BUILTIN_MATERIALIZER_MODE`]),
//! `[project-materializers.<id>]` from trusted configuration, and
//! `[[project_materializers]]` parts of Extensions that trusted configuration
//! enables. A descriptor in a checkout's own
//! configuration (repository scopes, an unenrolled workspace file) is
//! reported and never run.

#![allow(clippy::disallowed_methods)] // CLI commands print to stdout/stderr

use crate::config::ConfigResult;
use ah_config_types::policy_floor::ConfigScopeTier;
use ah_project_materializer::protocol::{ClosureReason, PROTOCOL_VERSION, Plan, SourceSpec};
use ah_project_materializer::registry::{
    DescriptorOrigin, ExtensionMaterializer, PLAIN_GIT_ID, ProjectMaterializerDescriptor,
    ProjectMaterializerRegistry,
};
use ah_project_materializer::{
    InvocationKey, PreparerDirs, PreparerOptions, ProjectMaterializerClient,
    ProjectMaterializerPreparer, capability,
};
use anyhow::{Context as _, bail};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// `ah workspace materialize`.
#[derive(Args, Debug, Clone)]
pub struct MaterializeArgs {
    /// Prepared workspace root. Must not exist or must be an empty directory.
    pub destination: PathBuf,
    /// Workspace source repository and revision, `REPO@REV` (default: the
    /// workspace root checkout at `HEAD`).
    #[arg(long)]
    pub source: Option<String>,
    /// Project selection; repeatable.
    #[arg(long = "project", required = true)]
    pub projects: Vec<String>,
    /// Optional repository subset; repeatable. The closure adds their
    /// dependencies.
    #[arg(long = "repo")]
    pub repos: Vec<String>,
    /// Registered materializer to use.
    #[arg(long, default_value = PLAIN_GIT_ID)]
    pub materializer: String,
    /// Durable invocation key (default: derived from the plan and the
    /// destination, so repeating the command retries the same invocation).
    #[arg(long)]
    pub invocation_key: Option<String>,
    /// Run describe/resolve/plan; print the plan and required grants; write
    /// nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Output format.
    #[arg(long, value_enum, default_value = "text")]
    pub format: MaterializeFormat,
}

/// Output format of `ah workspace materialize`.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum MaterializeFormat {
    /// Human-readable.
    Text,
    /// One JSON document.
    Json,
}

/// The internal mode in which `ah` serves a built-in materializer:
/// `ah __project-materializer <id>` reads one protocol request on stdin and
/// writes the response on stdout. Not a user command; it is the argv of the
/// built-in descriptor.
pub const BUILTIN_MATERIALIZER_MODE: &str = "__project-materializer";

/// Serve a built-in materializer when `arguments` (the whole argv) is exactly
/// `ah __project-materializer plain-git`, returning the exit code; `None` for
/// every other command line. Called first thing in `main`, before the
/// runtime, Clap, configuration and logging, so a sandboxed `describe` or
/// `plan` touches nothing but its request and response.
pub fn maybe_serve_builtin_materializer(arguments: &[std::ffi::OsString]) -> Option<i32> {
    match arguments {
        [_, mode, id] if mode == BUILTIN_MATERIALIZER_MODE && id == PLAIN_GIT_ID => {
            Some(ah_project_materializer::adapter::serve(
                &ah_git_materializer::GitMaterializer,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            ))
        }
        _ => None,
    }
}

/// The registry this invocation sees: the built-in adapter, trusted
/// configuration, and Extensions trusted configuration enables.
///
/// The built-in `plain-git` adapter is this very executable in its internal
/// materializer mode, so it exists wherever `ah` is installed, whatever the
/// packaging channel. (`ah-git-materializer` is the same adapter as a
/// standalone executable, for the conformance suite and other preparers.)
pub fn build_registry(
    config: &ConfigResult,
    warnings: &mut Vec<String>,
) -> ProjectMaterializerRegistry {
    let mut registry = ProjectMaterializerRegistry::new();
    if let Ok(program) = std::env::current_exe() {
        registry.register_builtin(ProjectMaterializerDescriptor {
            id: PLAIN_GIT_ID.to_string(),
            argv: vec![
                program.display().to_string(),
                BUILTIN_MATERIALIZER_MODE.to_string(),
                PLAIN_GIT_ID.to_string(),
            ],
            protocol_version: PROTOCOL_VERSION,
            config: None,
            required_capabilities: vec![
                capability::NETWORK_FETCH.to_string(),
                capability::CREDENTIALS_REPOSITORY.to_string(),
            ],
            origin: DescriptorOrigin::Builtin,
        });
    }
    registry.register_from_configuration(&config.resolved_json, &config.provenance);
    let roots = ah_extensions::extensions_store_roots();
    for contribution in enabled_extension_materializers(config, &roots, warnings) {
        registry.register_extension(contribution);
    }
    registry
}

/// The `[[project_materializers]]` parts of every installed Extension whose
/// enablement only configured-tier layers set. An Extension a checkout's own
/// configuration enabled contributes nothing here.
/// An enabled Extension that cannot be loaded, or one that only untrusted
/// configuration enabled, is reported in `warnings`.
pub fn enabled_extension_materializers(
    config: &ConfigResult,
    store_roots: &[PathBuf],
    warnings: &mut Vec<String>,
) -> Vec<ExtensionMaterializer> {
    let store = ah_extensions::DirExtensionStore::new(store_roots.to_vec());
    let mut names = std::collections::BTreeSet::new();
    // The per-Extension keys (`extensions.<name>.*`), skipping the section's
    // own reserved keys (`default`, `trust`).
    if let Some(entries) = config.resolved_json.get("extensions").and_then(Value::as_object) {
        for (name, entry) in ah_extensions::fragment::per_extension_entries(entries) {
            let enabled = entry.get("enabled").and_then(Value::as_bool) == Some(true);
            let disabled = entry.get("disabled").and_then(Value::as_bool) == Some(true);
            if !enabled || disabled {
                continue;
            }
            let key = format!("extensions.{name}.enabled");
            let trusted = config.provenance.changes.get(&key).is_some_and(|history| {
                history.iter().all(|(scope, _)| {
                    config.provenance.trust_tier(*scope) == ConfigScopeTier::Configured
                })
            });
            if trusted {
                names.insert(name.clone());
            } else {
                warnings.push(format!(
                    "Extension {name} is enabled by untrusted configuration; its materializers \
                     are not registered"
                ));
            }
        }
    }
    let mut contributions = Vec::new();
    for name in names {
        let Some(dir) = store.extension_dir(&name) else {
            continue;
        };
        let extension = match ah_extensions::load_extension(&dir) {
            Ok(extension) => extension,
            Err(error) => {
                warnings.push(format!("cannot load the enabled Extension {name}: {error}"));
                continue;
            }
        };
        for part in &extension.manifest.project_materializers {
            let executable = dir.join(&part.executable);
            let mut argv = vec![executable.display().to_string()];
            argv.extend(part.args.iter().cloned());
            contributions.push(ExtensionMaterializer {
                extension: extension.manifest.name.clone(),
                version: extension.manifest.version.clone(),
                id: part.id.clone(),
                argv,
                protocol_version: part.protocol_version,
                config: None,
                required_capabilities: part.required_capabilities.clone(),
            });
        }
    }
    contributions
}

/// Parse `REPO@REV` (the last `@` separates them, so an SSH URL keeps its
/// own).
fn parse_source(text: &str) -> anyhow::Result<SourceSpec> {
    let (repository, revision) = text
        .rsplit_once('@')
        .filter(|(repo, rev)| !repo.is_empty() && !rev.is_empty())
        .with_context(|| format!("--source {text} is not REPO@REV"))?;
    Ok(SourceSpec {
        repository: absolute_if_local(repository),
        revision: revision.to_string(),
    })
}

/// A repository given as an existing local path is passed as an absolute path.
fn absolute_if_local(repository: &str) -> String {
    let path = Path::new(repository);
    if !repository.contains("://") && path.exists() {
        if let Ok(absolute) = dunce::canonicalize(path) {
            return absolute.display().to_string();
        }
    }
    repository.to_string()
}

fn default_source(cwd: &Path, config: &ConfigResult) -> anyhow::Result<SourceSpec> {
    let root = match &config.workspace {
        Some(resolution) => resolution.workspace.root.clone(),
        None => {
            ah_core::workspace::detect_workspace(cwd)
                .context("not in a workspace; pass --source REPO@REV")?
                .root
        }
    };
    Ok(SourceSpec {
        repository: dunce::canonicalize(&root).unwrap_or(root).display().to_string(),
        revision: "HEAD".to_string(),
    })
}

/// Where the preparer keeps its cache and durable state on this machine.
pub(crate) fn preparer_dirs() -> anyhow::Result<PreparerDirs> {
    let base = ah_core::project_materializer_dir()
        .context("no local data directory for the materializer cache")?;
    Ok(PreparerDirs {
        cache_dir: base.join("cache"),
        state_dir: base.join("state"),
    })
}

fn reasons_text(reasons: &[ClosureReason]) -> String {
    reasons.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

/// The grants a plan needs, as JSON.
fn required_grants(plan: &Plan) -> Value {
    json!({
        "repositories": plan.repositories.iter().map(|repo| json!({
            "id": repo.id,
            "url": repo.url,
            "commit": repo.commit,
        })).collect::<Vec<_>>(),
        "credentials": plan.required_credentials,
        "capabilities": plan.required_capabilities,
    })
}

fn print_plan(
    descriptor: &ProjectMaterializerDescriptor,
    plan: &Plan,
    isolation: &str,
    fetch_isolation: &str,
    source: &str,
) {
    println!("Materializer: {} ({})", descriptor.id, descriptor.origin);
    println!("Source: {source}");
    println!("Snapshot: {}", plan.snapshot_id);
    println!("Plan isolation: {isolation}");
    println!("Fetch isolation: {fetch_isolation}");
    println!("Projects: {}", plan.projects.join(", "));
    println!("Closure:");
    for repo in &plan.repositories {
        println!(
            "  {:<20} {:<30} {}  ({})",
            repo.id,
            repo.path,
            repo.commit,
            reasons_text(&repo.reasons)
        );
    }
    println!("Required grants:");
    let ids: Vec<&str> = plan.repositories.iter().map(|repo| repo.id.as_str()).collect();
    println!("  repositories: {}", ids.join(", "));
    if plan.required_credentials.is_empty() {
        println!("  credentials: (none)");
    } else {
        for credential in &plan.required_credentials {
            println!(
                "  credential {} for {}",
                credential.reference,
                credential.repositories.join(", ")
            );
        }
    }
    println!("  capabilities: {}", plan.required_capabilities.join(", "));
}

/// Run `ah workspace materialize`.
pub async fn run(args: &MaterializeArgs, cwd: &Path, config: &ConfigResult) -> anyhow::Result<()> {
    // The registry must see every layer the checkout brings, so that a
    // descriptor it ships is judged (and refused) rather than silently absent:
    // without `--repo` the process-wide resolution has no repository layers,
    // so resolve again from the repository this command runs in, as
    // `ah config --explain` does.
    let reloaded;
    let config = match (
        &config.paths.repo,
        config_core::paths::discover_repo_root(cwd),
    ) {
        (None, Some(root)) => {
            reloaded = crate::config::load_config(Some(&root.to_string_lossy()), None, None)?;
            &reloaded
        }
        _ => config,
    };
    let mut warnings = Vec::new();
    let registry = build_registry(config, &mut warnings);
    for warning in &warnings {
        eprintln!("warning: {warning}");
    }
    for refused in registry.refused() {
        eprintln!(
            "warning: materializer {} not registered: {}",
            refused.id, refused.reason
        );
    }
    let descriptor = registry
        .select(&args.materializer)
        .map_err(|message| anyhow::anyhow!(message))?
        .clone();

    // A symlinked or non-directory destination is refused before anything
    // runs. A non-empty one is refused by the preparer right before it would
    // invoke `materialize` — unless this invocation key already published it,
    // which makes repeating the command an idempotent retry. A dry run has no
    // key to retry, so it refuses an occupied destination up front.
    let destination = std::path::absolute(&args.destination)
        .with_context(|| format!("cannot resolve {}", args.destination.display()))?;
    match ah_project_materializer::validate::check_destination(&destination) {
        Ok(_) => {}
        Err(ah_project_materializer::validate::DestinationError::NotEmpty(_)) if !args.dry_run => {}
        Err(error) => return Err(error.into()),
    }

    let source = match &args.source {
        Some(text) => parse_source(text)?,
        None => default_source(cwd, config)?,
    };

    // A dry run keeps its cache and state in a temporary directory that is
    // removed afterwards: it writes nothing that outlives it.
    let temporary;
    let dirs = if args.dry_run {
        temporary = tempfile::tempdir().context("cannot create a temporary preparer directory")?;
        PreparerDirs {
            cache_dir: temporary.path().join("cache"),
            state_dir: temporary.path().join("state"),
        }
    } else {
        preparer_dirs()?
    };
    let client = ProjectMaterializerClient::new(descriptor.clone())?;
    let preparer = ProjectMaterializerPreparer::new(
        client,
        dirs,
        PreparerOptions {
            fall_back_to_unconfined: true,
            // This command acts for the user who runs it, on the user's own
            // repositories: `resolve` and `materialize` fetch with the user's
            // network, Git configuration and credentials (SSH keys, agent,
            // credential helpers), which a confined fetch cannot see. It is
            // the one caller that may choose this, and it reports it
            // (`fetch_isolation`). Unattended preparation confines them.
            fetch_isolation: ah_project_materializer::Isolation::Unconfined,
            ..PreparerOptions::default()
        },
    );
    let fetch_isolation = preparer.fetch_isolation().as_str();

    preparer.describe().await?;
    let snapshot = preparer.resolve(&source).await?;
    let repositories = (!args.repos.is_empty()).then_some(args.repos.as_slice());
    let planned = preparer.plan(&snapshot, &args.projects, repositories).await?;
    if planned.isolation == ah_project_materializer::Isolation::Unconfined {
        // The fallback this interactive command opts into must never be
        // silent: the plan was not verified pure.
        eprintln!(
            "warning: no sandbox is available here, so describe and plan ran unconfined \
             (Plan isolation: unconfined); their purity was not enforced"
        );
    }
    let authorized = preparer.authorize(
        &planned.plan,
        &snapshot,
        &args.projects,
        repositories,
        None,
        &destination,
    )?;
    let source_text = format!(
        "{}@{} -> {}",
        snapshot.source.repository, snapshot.source.revision, snapshot.source.commit
    );

    if args.dry_run {
        match args.format {
            MaterializeFormat::Json => println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "materializer": descriptor.id,
                    "origin": descriptor.origin.to_string(),
                    "source": snapshot.source,
                    "snapshot_id": snapshot.id,
                    "plan_isolation": planned.isolation.as_str(),
                    "fetch_isolation": fetch_isolation,
                    "plan": planned.plan,
                    "required_grants": required_grants(&planned.plan),
                    "dry_run": true,
                }))?
            ),
            MaterializeFormat::Text => {
                print_plan(
                    &descriptor,
                    &planned.plan,
                    planned.isolation.as_str(),
                    fetch_isolation,
                    &source_text,
                );
                println!("Dry run: nothing was materialized.");
            }
        }
        return Ok(());
    }

    let key = match &args.invocation_key {
        Some(key) => InvocationKey::new(key.clone())?,
        None => InvocationKey::derived(authorized.digest(), authorized.destination()),
    };
    let done = preparer.materialize(&authorized, &key, None).await?;
    match args.format {
        MaterializeFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "materializer": descriptor.id,
                "source": snapshot.source,
                "snapshot_id": snapshot.id,
                "plan_isolation": planned.isolation.as_str(),
                "fetch_isolation": fetch_isolation,
                "plan": planned.plan,
                "destination": done.destination,
                "invocation_key": done.key.as_str(),
                "invoked": done.invoked,
                "result": done.result,
            }))?
        ),
        MaterializeFormat::Text => {
            print_plan(
                &descriptor,
                &planned.plan,
                planned.isolation.as_str(),
                fetch_isolation,
                &source_text,
            );
            if done.invoked {
                println!(
                    "Materialized {} repositories into {} (invocation key {}).",
                    done.result.repositories.len(),
                    done.destination.display(),
                    done.key
                );
            } else {
                println!(
                    "Already materialized into {} (invocation key {}); nothing was invoked.",
                    done.destination.display(),
                    done.key
                );
            }
        }
    }
    if done.result.repositories.is_empty() {
        bail!("the materialization produced no repositories");
    }
    Ok(())
}
