// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extras <SUBCOMMAND>` — manage Extras and the declared/default set.
//!
//! Thin argv + rendering layer over [`ah_extras::manage`], which holds the
//! shared (CLI + REST) logic.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use ah_extras::manage::{self, ExtrasScope, MutationOutcome};
use ah_extras::{OrgContext, PublisherIdentity};

use crate::config::ConfigResult;

/// The config scope an `add`/`remove` edits, as a clap `ValueEnum`. Maps to the
/// crate-shared [`ExtrasScope`]; the workspace scopes (`repo`/`repo-user`) are
/// untrusted and surface the EX3 policy floor.
#[derive(Debug, Clone, Copy, ValueEnum, Default)]
pub enum ScopeArg {
    /// The per-user config (`$AH_HOME/config.toml`) — the default.
    #[default]
    User,
    /// The repository config (`.agents/config.toml`) — untrusted (policy floor).
    Repo,
    /// The per-user repository config (`.agents/config.user.toml`) — untrusted.
    RepoUser,
}

impl From<ScopeArg> for ExtrasScope {
    fn from(scope: ScopeArg) -> Self {
        match scope {
            ScopeArg::User => ExtrasScope::User,
            ScopeArg::Repo => ExtrasScope::Repo,
            ScopeArg::RepoUser => ExtrasScope::RepoUser,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct ExtrasArgs {
    /// Emit JSON instead of human output
    #[arg(long)]
    pub json: bool,

    #[command(subcommand)]
    pub command: ExtrasCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ExtrasCommands {
    /// List available and default-enabled Extras (by scope).
    List,
    /// Show an Extra's manifest: skills, MCP servers, plugins, required
    /// credentials, declared capabilities.
    Info {
        /// The Extra name (as stored under `$AH_HOME/extras/<name>`).
        name: String,
    },
    /// Add an Extra to the default set at the chosen scope. `--from <PATH>`
    /// adds from a local file/directory (the primitive the Marketplace install
    /// reduces to).
    Add {
        /// The Extra name to add to the default set.
        name: String,
        /// Add the Extra from this local file/directory (the add-from-file
        /// primitive). When omitted, `<NAME>` must already exist in the store.
        #[arg(long)]
        from: Option<PathBuf>,
        /// The config scope to edit (default: user).
        #[arg(long, value_enum, default_value_t = ScopeArg::User)]
        scope: ScopeArg,
    },
    /// Remove an Extra from the default set at the chosen scope.
    Remove {
        /// The Extra name to remove from the default set.
        name: String,
        /// The config scope to edit (default: user).
        #[arg(long, value_enum, default_value_t = ScopeArg::User)]
        scope: ScopeArg,
        /// Also delete the Extra's files from the local store.
        #[arg(long)]
        purge: bool,
    },
    /// Fetch a signed Extra from a registry, verify its signature, and add it
    /// (reduces to add-from-file). `--marketplace <DIR>` fetches+verifies from a
    /// signed registry root; `--from <PATH>` installs from a local source over
    /// the same code path.
    Install {
        /// The Extra reference: `NAME` or `NAME@VERSION`.
        spec: String,
        /// Install from this local file/directory (the add-from-file path the
        /// Marketplace install reduces to).
        #[arg(long)]
        from: Option<PathBuf>,
        /// Fetch+verify from this signed registry root (a Marketplace mirror or
        /// a `.ah/org/extras` directory). Overridable via `AH_EXTRAS_MARKETPLACE`.
        #[arg(long)]
        marketplace: Option<PathBuf>,
        /// The config scope to edit (default: user).
        #[arg(long, value_enum, default_value_t = ScopeArg::User)]
        scope: ScopeArg,
    },
    /// Publish an Extra: sign + version + content-address it and write the
    /// artifact to a registry. An outward publish requires the
    /// `publication.approve` grant; `--org-internal` publishes to the workspace's
    /// `.ah/org/extras` set without it.
    Publish {
        /// The Extra directory to publish.
        path: PathBuf,
        /// Publish to the workspace's org-internal `.ah/org/extras` set (ungated)
        /// instead of an outward Marketplace registry.
        #[arg(long)]
        org_internal: bool,
        /// The outward registry root to publish into (required unless
        /// `--org-internal`).
        #[arg(long)]
        marketplace: Option<PathBuf>,
        /// The requesting person id (resolved against `.ah/org/org.toml` for the
        /// `publication.approve` gate). Defaults to the OS user.
        #[arg(long = "as")]
        requester: Option<String>,
    },
}

impl ExtrasArgs {
    /// Execute the extras command set.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let json = self.json;
        match self.command {
            ExtrasCommands::List => list_extras(config, json),
            ExtrasCommands::Info { name } => info_extra(&name, json),
            ExtrasCommands::Add { name, from, scope } => {
                let outcome =
                    manage::add_extra(&config.paths, &name, from.as_deref(), scope.into())?;
                report_mutation(scope, &name, "added to", &outcome, json);
                Ok(())
            }
            ExtrasCommands::Remove { name, scope, purge } => {
                let default = manage::remove_extra(&config.paths, &name, scope.into(), purge)?;
                report_mutation(
                    scope,
                    &name,
                    "removed from",
                    &MutationOutcome {
                        default,
                        floor_warning: None,
                    },
                    json,
                );
                Ok(())
            }
            ExtrasCommands::Install {
                spec,
                from,
                marketplace,
                scope,
            } => {
                let marketplace = marketplace
                    .or_else(|| std::env::var_os("AH_EXTRAS_MARKETPLACE").map(PathBuf::from));
                let outcome = manage::install_extra(
                    &config.paths,
                    &spec,
                    from.as_deref(),
                    scope.into(),
                    marketplace.as_deref(),
                )?;
                report_mutation(scope, &spec, "installed and added to", &outcome, json);
                Ok(())
            }
            ExtrasCommands::Publish {
                path,
                org_internal,
                marketplace,
                requester,
            } => publish(
                config,
                &path,
                org_internal,
                marketplace.as_deref(),
                requester,
                json,
            ),
        }
    }
}

/// Resolve the workspace repo root (where `.ah/org/` lives) from the config
/// paths, falling back to the current directory.
fn repo_root(config: &ConfigResult) -> PathBuf {
    config
        .paths
        .repo
        .as_deref()
        .and_then(|p| p.parent().and_then(|a| a.parent()))
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn publish(
    config: &ConfigResult,
    path: &std::path::Path,
    org_internal: bool,
    marketplace: Option<&std::path::Path>,
    requester: Option<String>,
    json: bool,
) -> Result<()> {
    let repo_root = repo_root(config);
    let requester = requester
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "local-developer".to_string()));
    let org = OrgContext::load(&repo_root)?;
    let publisher = PublisherIdentity::load_or_create(&ah_extras::extras_store_root(), &requester)?;

    let (target, registry_root) = if org_internal {
        (
            manage::PublishTarget::OrgInternal,
            repo_root.join(".ah/org/extras"),
        )
    } else {
        let root = marketplace.map(PathBuf::from).ok_or_else(|| {
            anyhow::anyhow!(
                "outward publish requires `--marketplace <dir>` (or use `--org-internal`)"
            )
        })?;
        (manage::PublishTarget::Outward, root)
    };

    let audit = ah_extras::audit::JsonlAuditSink::new(
        ah_extras::extras_store_root().join("publish-audit.jsonl"),
    );
    let outcome = manage::publish_extra(
        manage::PublishRequest {
            path,
            registry_root: &registry_root,
            target,
            requester: &requester,
            org: &org,
            publisher: &publisher,
        },
        &audit,
    )?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "target": outcome.target,
                "versionIdentity": outcome.version_identity.to_string(),
                "artifactDir": outcome.artifact_dir.display().to_string(),
            }))?
        );
    } else {
        println!(
            "Published '{}' ({}) to the {} registry at {}",
            outcome.version_identity,
            outcome.target,
            outcome.target,
            registry_root.display()
        );
        println!("  artifact: {}", outcome.artifact_dir.display());
    }
    Ok(())
}

fn list_extras(config: &ConfigResult, json: bool) -> Result<()> {
    let set = manage::effective_default(&config.provenance);
    let installed = manage::installed_extras();

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "default": set.effective,
                "installed": installed,
                "clamped": set.clamped,
            }))?
        );
        return Ok(());
    }

    if set.effective.is_empty() {
        println!("Default Extras (effective, after the policy floor): (none)");
    } else {
        println!("Default Extras (effective, after the policy floor):");
        for reference in &set.effective {
            println!("  - {reference}");
        }
    }
    if !set.clamped.is_empty() {
        println!();
        println!("Clamped by the monotonic policy floor:");
        for reason in &set.clamped {
            println!("  ! {reason}");
        }
    }
    println!();
    if installed.is_empty() {
        println!("Installed in the local store: (none)");
    } else {
        println!("Installed in the local store:");
        for name in &installed {
            println!("  - {name}");
        }
    }
    Ok(())
}

fn info_extra(name: &str, json: bool) -> Result<()> {
    let info = manage::extra_info(name)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "name": info.name,
                "version": info.version,
                "description": info.description,
                "privileged": info.privileged,
                "content_address": info.content_address,
                "skills": info.skills,
                "mcp_servers": info.mcp_servers.iter().map(|(n, t)| json!({"name": n, "transport": t})).collect::<Vec<_>>(),
                "credentials": info.credentials.iter().map(|(n, k)| json!({"name": n, "kind": k})).collect::<Vec<_>>(),
                "plugins": info.plugins,
            }))?
        );
        return Ok(());
    }

    println!("Extra: {} ({})", info.name, info.version);
    println!("  {}", info.description);
    println!(
        "  privileged: {} (grants secret/MCP/plugin access → security-critical)",
        info.privileged
    );
    if !info.skills.is_empty() {
        println!("  skills:");
        for skill in &info.skills {
            println!("    - {skill}");
        }
    }
    if !info.mcp_servers.is_empty() {
        println!("  mcp servers:");
        for (name, transport) in &info.mcp_servers {
            println!("    - {name} ({transport})");
        }
    }
    if !info.credentials.is_empty() {
        println!("  required credentials:");
        for (name, kind) in &info.credentials {
            println!("    - {name} ({kind})");
        }
    }
    if !info.plugins.is_empty() {
        println!("  plugins:");
        for plugin in &info.plugins {
            println!("    - {plugin}");
        }
    }
    Ok(())
}

fn report_mutation(
    scope: ScopeArg,
    reference: &str,
    verb: &str,
    outcome: &MutationOutcome,
    json: bool,
) {
    let scope: ExtrasScope = scope.into();
    if let Some(warning) = &outcome.floor_warning {
        eprintln!("warning: {warning}");
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "scope": scope.as_str(),
                "reference": reference,
                "default": outcome.default,
                "floorWarning": outcome.floor_warning,
            }))
            .unwrap_or_default()
        );
        return;
    }
    println!(
        "Extra '{reference}' {verb} the [extras] default set at the {} scope.",
        scope.as_str()
    );
    if outcome.default.is_empty() {
        println!("  default set at this scope is now empty");
    } else {
        println!(
            "  default set at this scope: {}",
            outcome.default.join(", ")
        );
    }
}
