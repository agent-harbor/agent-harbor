// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah extensions <SUBCOMMAND>` — manage Extensions and the declared/default set.
//!
//! Thin argv + rendering layer over [`ah_extensions::manage`], which holds the
//! shared (CLI + REST) logic.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use ah_extensions::manage::{self, ExtensionsScope, MutationOutcome, TrustPolicy};
use ah_extensions::store::ExtensionStore as _;
use ah_extensions::{ExtensionRef, OrgContext, PublisherIdentity, RevocationList, load_extension};

use crate::config::ConfigResult;

/// Resolve the install-time trust policy from the merged `[extensions.trust]`
/// config (EX7), falling back to the engine default (`warn` on unsigned).
fn trust_policy(config: &ConfigResult) -> TrustPolicy {
    let trust = config.config.extensions().and_then(|e| e.trust());
    TrustPolicy::from_tokens(
        trust.and_then(|t| t.unsigned).map(|u| u.as_token()),
        trust.and_then(|t| t.require_signature),
    )
}

/// Confirm-before-install gate (EX7). A local `--from` source is UNSIGNED; when
/// it is also **privileged** (requests security-sensitive access) and the trust
/// policy would `warn`, require explicit approval: `--yes`, or an interactive
/// "yes". A `refuse` policy is left to fail closed in the service; an `allow`
/// policy installs silently. Non-interactive contexts without `--yes` defer to
/// the policy (the deterministic path), never blocking on a prompt.
fn confirm_unsigned_install(
    name: &str,
    from: &Path,
    policy: &TrustPolicy,
    yes: bool,
) -> Result<()> {
    if yes {
        return Ok(());
    }
    // Unknown/unloadable source is treated as privileged (fail-safe).
    let privileged = load_extension(from).map(|e| e.is_privileged()).unwrap_or(true);
    if !privileged {
        return Ok(());
    }
    match policy.enforce(false, name) {
        // `allow` installs silently; `refuse` is failed closed downstream with a
        // clear error — neither needs a confirmation prompt.
        Ok(None) | Err(_) => Ok(()),
        // `warn`: confirm interactively; defer to the policy otherwise.
        Ok(Some(_)) => {
            if std::io::stdin().is_terminal() {
                eprint!(
                    "Extension '{name}' is PRIVILEGED (requests security-sensitive access) and is being \
                     installed from an UNSIGNED source. Install anyway? [y/N] "
                );
                std::io::stderr().flush().ok();
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    bail!(
                        "aborted: install of unsigned privileged Extension '{name}' not confirmed"
                    );
                }
            }
            Ok(())
        }
    }
}

/// `ah extensions revoke <NAME@VERSION>` — record a revocation so the version is
/// refused at install (registry `revocations.toml`) and at launch (the local
/// store's `revocations.toml`).
fn revoke(
    spec: &str,
    marketplace: Option<&Path>,
    reason: Option<String>,
    json: bool,
) -> Result<()> {
    let reference: ExtensionRef = spec
        .parse()
        .map_err(|err| anyhow::anyhow!("invalid Extension reference '{spec}': {err}"))?;
    let version = reference.version.clone().ok_or_else(|| {
        anyhow::anyhow!("revoke requires a pinned version: `ah extensions revoke <NAME@VERSION>`")
    })?;
    let dir = marketplace
        .map(PathBuf::from)
        .unwrap_or_else(ah_extensions::extensions_store_root);
    let list = RevocationList::revoke_and_save(&dir, &reference.name, &version, None, reason)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "revoked": format!("{}@{}", reference.name, version),
                "revocationsFile": dir.join(ah_extensions::revocation::REVOCATIONS_FILE).display().to_string(),
                "total": list.revocations.len(),
            }))?
        );
    } else {
        println!(
            "Revoked '{}@{}'. It will be refused at install and at launch.",
            reference.name, version
        );
        println!(
            "  recorded in: {}",
            dir.join(ah_extensions::revocation::REVOCATIONS_FILE).display()
        );
    }
    Ok(())
}

/// The config scope an `add`/`remove` edits, as a clap `ValueEnum`. Maps to the
/// crate-shared [`ExtensionsScope`]; the workspace scopes (`repo`/`repo-user`) are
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

impl From<ScopeArg> for ExtensionsScope {
    fn from(scope: ScopeArg) -> Self {
        match scope {
            ScopeArg::User => ExtensionsScope::User,
            ScopeArg::Repo => ExtensionsScope::Repo,
            ScopeArg::RepoUser => ExtensionsScope::RepoUser,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct ExtensionsArgs {
    /// Emit JSON instead of human output
    #[arg(long)]
    pub json: bool,

    #[command(subcommand)]
    pub command: ExtensionsCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ExtensionsCommands {
    /// List available and default-enabled Extensions (installed and built-in),
    /// each with its enablement state and where it comes from.
    List {
        /// Only Extensions whose manifest declares this category (`practice`).
        #[arg(long)]
        category: Option<String>,
    },
    /// Enable an Extension at one scope: write `extensions.<NAME>.enabled =
    /// true` there (or, with `--clear`, remove the key). Installs nothing.
    Enable(super::enablement::EnablementArgs),
    /// Disable an Extension at one scope: write `extensions.<NAME>.enabled =
    /// false` there (or, with `--clear`, remove the key). The only command that
    /// turns off a built-in enabled by default. Purges nothing.
    Disable(super::enablement::EnablementArgs),
    /// Show an Extension's manifest: skills, MCP servers, plugins, required
    /// credentials, declared capabilities.
    Info {
        /// The Extension name (as stored under `$AH_HOME/extras/<name>`).
        name: String,
    },
    /// Edit or show an Extension's typed `[[options]]` (EX13). `--set KEY=VALUE
    /// [--scope org|team|workspace|repo]` writes the stored option at the chosen
    /// scope into the `extensions` fragment; with no `--set`, prints the resolved
    /// effective option map (stored scope options + defaults + per-task `--with`
    /// overrides), resolving `secret-ref` options through the vault under
    /// `--resolve`.
    Options(super::options::OptionsArgs),
    /// Add an Extension to the default set at the chosen scope. `--from <PATH>`
    /// adds from a local file/directory (the primitive the Marketplace install
    /// reduces to).
    Add {
        /// The Extension name to add to the default set.
        name: String,
        /// Add the Extension from this local file/directory (the add-from-file
        /// primitive). When omitted, `<NAME>` must already exist in the store.
        #[arg(long)]
        from: Option<PathBuf>,
        /// The config scope to edit (default: user).
        #[arg(long, value_enum, default_value_t = ScopeArg::User)]
        scope: ScopeArg,
        /// Skip the interactive confirm-before-install prompt for a privileged /
        /// unsigned Extension (required in non-interactive contexts to auto-approve).
        #[arg(long)]
        yes: bool,
    },
    /// Remove an Extension from the default set at the chosen scope.
    Remove {
        /// The Extension name to remove from the default set.
        name: String,
        /// The config scope to edit (default: user).
        #[arg(long, value_enum, default_value_t = ScopeArg::User)]
        scope: ScopeArg,
        /// Also delete the Extension's files from the local store.
        #[arg(long)]
        purge: bool,
    },
    /// Fetch a signed Extension from a registry, verify its signature, and add it
    /// (reduces to add-from-file). `--marketplace <DIR>` fetches+verifies from a
    /// signed registry root; `--from <PATH>` installs from a local source over
    /// the same code path.
    Install {
        /// The Extension reference: `NAME` or `NAME@VERSION`.
        spec: String,
        /// Install from this local file/directory (the add-from-file path the
        /// Marketplace install reduces to).
        #[arg(long)]
        from: Option<PathBuf>,
        /// Fetch+verify from this signed registry root (a Marketplace mirror or
        /// a `.ah/org/extensions` directory). Overridable via `AH_EXTRAS_MARKETPLACE`.
        #[arg(long)]
        marketplace: Option<PathBuf>,
        /// The config scope to edit (default: user).
        #[arg(long, value_enum, default_value_t = ScopeArg::User)]
        scope: ScopeArg,
        /// Skip the interactive confirm-before-install prompt for a privileged /
        /// unsigned Extension (required in non-interactive contexts to auto-approve).
        #[arg(long)]
        yes: bool,
    },
    /// Revoke an Extension version in a registry: a compromised/withdrawn
    /// `name@version` is recorded in the registry's `revocations.toml` and is
    /// refused at install AND at launch. Also writes the local store's
    /// `revocations.toml` (consulted at launch) unless `--marketplace` is given.
    Revoke {
        /// The Extension reference to revoke: `NAME@VERSION` (a bare `NAME` revokes
        /// every version).
        spec: String,
        /// The registry root whose `revocations.toml` to edit. When omitted, the
        /// local store root (`$AH_HOME/extras`) is edited (launch enforcement).
        #[arg(long)]
        marketplace: Option<PathBuf>,
        /// A human-readable reason for the revocation (surfaced in the refusal).
        #[arg(long)]
        reason: Option<String>,
    },
    /// Run a connector's MCP server behind the Connector Tool Gateway: read-only
    /// tools run, write-gated tools are held as approval proposals instead of
    /// running, forbidden tools are refused. The launch path wraps every
    /// connector's stdio MCP server in this command; run it by hand only to
    /// test a connector's policy.
    #[command(name = "connector-gateway")]
    ConnectorGateway(super::gateway::GatewayArgs),
    /// Internal: run one approved call's connector server in a fresh sandbox
    /// with its executor credentials brokered (Department SaaS Connectors
    /// M7e). The server's approved-call executor starts it with a plan it
    /// wrote; it is not meant to be run by hand.
    #[command(name = "connector-call", hide = true)]
    ConnectorCall(super::connector_call::ConnectorCallArgs),
    /// Publish an Extension: sign + version + content-address it and write the
    /// artifact to a registry. An outward publish requires the
    /// `publication.approve` grant; `--org-internal` publishes to the workspace's
    /// `.ah/org/extensions` set without it.
    Publish {
        /// The Extension directory to publish.
        path: PathBuf,
        /// Publish to the workspace's org-internal `.ah/org/extensions` set (ungated)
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
    /// Promote a workspace's site pack to the organization's set, or publish
    /// it to a Marketplace, once a person approved its exact version
    /// (`org.change` to promote, `publication.approve` to publish). An
    /// Extension declaring site packs is refused by `publish`.
    #[command(name = "site-pack", subcommand)]
    SitePack(super::site_pack::SitePackCommands),
    /// An installed Extension's capability grants on a server: list each
    /// part's requests (intent forms included) and approvals, approve or
    /// narrow a part, deny it, or revoke one grant. Organization owner or
    /// operator only.
    Grants(super::grants::GrantsArgs),
}

impl ExtensionsArgs {
    /// Execute the extras command set.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let json = self.json;
        match self.command {
            ExtensionsCommands::List { category } => list_extras(config, category.as_deref(), json),
            ExtensionsCommands::Enable(args) => args.run(config, true, json),
            ExtensionsCommands::Disable(args) => args.run(config, false, json),
            ExtensionsCommands::Info { name } => info_extra(config, &name, json),
            ExtensionsCommands::Grants(args) => args.run(config, json).await,
            ExtensionsCommands::Options(args) => args.run(config, json).await,
            ExtensionsCommands::ConnectorGateway(args) => {
                let status = args.run(config).await?;
                if !status.success() {
                    anyhow::bail!("the connector's MCP server exited with {status}");
                }
                Ok(())
            }
            ExtensionsCommands::ConnectorCall(args) => {
                let status = args.run().await?;
                if !status.success() {
                    anyhow::bail!("the approved call's connector server exited with {status}");
                }
                Ok(())
            }
            ExtensionsCommands::Add {
                name,
                from,
                scope,
                yes,
            } => {
                let policy = trust_policy(config);
                // Confirm-before-install gate for a privileged / unsigned source.
                if let Some(from) = from.as_deref() {
                    confirm_unsigned_install(&name, from, &policy, yes)?;
                }
                let outcome = manage::add_extra(
                    &config.paths,
                    &name,
                    from.as_deref(),
                    scope.into(),
                    &policy,
                )?;
                report_mutation(scope, &name, "added to", &outcome, json);
                Ok(())
            }
            ExtensionsCommands::Remove { name, scope, purge } => {
                let default = manage::remove_extra(&config.paths, &name, scope.into(), purge)?;
                report_mutation(
                    scope,
                    &name,
                    "removed from",
                    &MutationOutcome {
                        default,
                        floor_warning: None,
                        trust_warning: None,
                    },
                    json,
                );
                Ok(())
            }
            ExtensionsCommands::Install {
                spec,
                from,
                marketplace,
                scope,
                yes,
            } => {
                let marketplace = marketplace
                    .or_else(|| std::env::var_os("AH_EXTRAS_MARKETPLACE").map(PathBuf::from));
                let policy = trust_policy(config);
                // A local `--from` source is unsigned: gate it. A `--marketplace`
                // source is signature-verified before install (trusted), so no
                // confirm gate is needed there.
                if let Some(from) = from.as_deref() {
                    let reference: ExtensionRef = spec.parse()?;
                    confirm_unsigned_install(&reference.name, from, &policy, yes)?;
                }
                let outcome = manage::install_extra(
                    &config.paths,
                    &spec,
                    from.as_deref(),
                    scope.into(),
                    marketplace.as_deref(),
                    &policy,
                )?;
                report_mutation(scope, &spec, "installed and added to", &outcome, json);
                Ok(())
            }
            ExtensionsCommands::Revoke {
                spec,
                marketplace,
                reason,
            } => revoke(&spec, marketplace.as_deref(), reason, json),
            ExtensionsCommands::Publish {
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
            ExtensionsCommands::SitePack(command) => command.run(&repo_root(config), json).await,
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
    let publisher =
        PublisherIdentity::load_or_create(&ah_extensions::extensions_store_root(), &requester)?;

    let (target, registry_root) = if org_internal {
        (
            manage::PublishTarget::OrgInternal,
            repo_root.join(".ah/org/extensions"),
        )
    } else {
        let root = marketplace.map(PathBuf::from).ok_or_else(|| {
            anyhow::anyhow!(
                "outward publish requires `--marketplace <dir>` (or use `--org-internal`)"
            )
        })?;
        (manage::PublishTarget::Outward, root)
    };

    let audit = ah_extensions::audit::JsonlAuditSink::new(
        ah_extensions::extensions_store_root().join("publish-audit.jsonl"),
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

/// One row of `ah extensions list`: an installed or built-in Extension, its
/// presentation fields, and its enablement in this configuration.
struct ListedExtension {
    name: String,
    source: String,
    title: Option<String>,
    description: String,
    categories: Vec<String>,
    provides: Vec<String>,
    /// The site packs the Extension declares (`[[site_packs]]`), so a fresh
    /// install shows which bundled packs it offers before any is enabled.
    site_packs: Vec<String>,
    enabled: bool,
    origin: String,
}

fn list_extras(config: &ConfigResult, category: Option<&str>, json: bool) -> Result<()> {
    if let Some(category) = category {
        if !ah_extensions::schema::REGISTERED_CATEGORIES.contains(&category) {
            bail!(
                "unknown category '{category}' (registered categories: {})",
                ah_extensions::schema::REGISTERED_CATEGORIES.join(", ")
            );
        }
    }
    let set = manage::effective_default(&config.provenance);
    let store = crate::extensions_resolve::resolution_store(config);
    let effective = crate::extensions_resolve::configured_effective_names(
        &config.resolved_json,
        &config.provenance,
        &store,
    );
    let describe = crate::extensions_resolve::scope_describer(config);
    let installed_names = manage::installed_extensions();
    let mut rows: Vec<ListedExtension> = Vec::new();
    let mut names: std::collections::BTreeSet<String> = installed_names.iter().cloned().collect();
    names.extend(store.builtins().entries().map(|entry| entry.name.clone()));
    for name in &names {
        let source = if store.installed().extension_dir(name).is_some() {
            "installed".to_string()
        } else {
            match store.builtins().get(name) {
                Some(entry) => format!("built-in {} ({})", entry.reference(), entry.tier.label()),
                None => continue,
            }
        };
        let Some(dir) = store.extension_dir(name) else {
            continue;
        };
        let manifest = match load_extension(&dir) {
            Ok(extra) => extra.manifest,
            Err(error) => {
                eprintln!("warning: Extension '{name}' could not be loaded: {error}");
                continue;
            }
        };
        if category.is_some_and(|c| !manifest.has_category(c)) {
            continue;
        }
        rows.push(ListedExtension {
            name: name.clone(),
            source,
            title: manifest.title.clone(),
            description: manifest.description.clone(),
            categories: manifest.categories.clone(),
            provides: manifest.provides.clone(),
            site_packs: manifest.site_packs.iter().map(|pack| pack.name.clone()).collect(),
            enabled: effective.contains(name),
            origin: ah_extensions::enablement::describe_enablement_origin(
                name,
                &config.provenance,
                &[],
                &[],
                &describe,
            ),
        });
    }
    for problem in store.builtins().problems() {
        eprintln!("warning: {problem}");
    }
    for name in store.unused_links() {
        eprintln!("warning: {}", ah_extensions::store::unused_link(&name));
    }
    let listed: std::collections::BTreeSet<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    let installed: Vec<&String> =
        installed_names.iter().filter(|n| listed.contains(n.as_str())).collect();
    let builtins: Vec<&str> = rows
        .iter()
        .filter(|r| r.source.starts_with("built-in"))
        .map(|r| r.name.as_str())
        .collect();

    if json {
        let extensions: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "name": row.name,
                    "source": row.source,
                    "title": row.title,
                    "description": row.description,
                    "categories": row.categories,
                    "provides": row.provides,
                    "sitePacks": row.site_packs,
                    "enabled": row.enabled,
                    "origin": row.origin,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "default": set.effective,
                "installed": installed,
                "builtins": builtins,
                "extensions": extensions,
                "category": category,
                "clamped": set.clamped,
            }))?
        );
        return Ok(());
    }

    if let Some(category) = category {
        println!("Extensions in category '{category}':");
    } else {
        println!("Extensions:");
    }
    if rows.is_empty() {
        println!("  (none)");
    }
    for row in &rows {
        let state = if row.enabled {
            "enabled"
        } else {
            "not enabled"
        };
        let title = row.title.as_deref().map(|t| format!(" — {t}")).unwrap_or_default();
        println!("  {} [{}]{title}: {state}", row.name, row.source);
        println!("    {}", row.description);
        if !row.provides.is_empty() {
            println!("    provides: {}", row.provides.join(", "));
        }
        if !row.site_packs.is_empty() {
            println!("    site packs: {}", row.site_packs.join(", "));
        }
        println!("    {}", row.origin);
    }
    println!();

    if set.effective.is_empty() {
        println!("Default Extensions (effective, after the policy floor): (none)");
    } else {
        println!("Default Extensions (effective, after the policy floor):");
        for reference in &set.effective {
            println!("  - {}", reference.escape_debug());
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

fn info_extra(config: &ConfigResult, name: &str, json: bool) -> Result<()> {
    // Installed Extensions first, then the built-ins ("installed by default").
    let store = crate::extensions_resolve::resolution_store(config);
    let info = match store.extension_dir(name) {
        Some(dir) => {
            manage::ExtensionInfoData::from_extra(&load_extension(&dir).with_context(|| {
                format!("failed to load Extension '{name}' from {}", dir.display())
            })?)
        }
        None => manage::extension_info(name)?,
    };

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
                "mcp_servers": info.mcp_servers.iter().map(|m| json!({"name": m.name, "transport": m.transport, "url": m.url, "command": m.command})).collect::<Vec<_>>(),
                "credentials": info.credentials.iter().map(|c| json!({"name": c.name, "kind": c.kind, "scopes": c.scopes, "inject_as": c.inject_as})).collect::<Vec<_>>(),
                "plugins": info.plugins,
                "ui_plugins": info.ui_plugins,
                "active_proxy_plugins": info.active_proxy_plugins,
                "affects_sessions": info.affects_sessions,
            }))?
        );
        return Ok(());
    }

    println!("Extension: {} ({})", info.name, info.version);
    println!("  {}", info.description);
    println!(
        "  privileged: {} (requests security-sensitive access; warning, not authority)",
        info.privileged
    );
    println!("  affects sessions: {}", info.affects_sessions);
    if !info.skills.is_empty() {
        println!("  skills:");
        for skill in &info.skills {
            println!("    - {skill}");
        }
    }
    if !info.mcp_servers.is_empty() {
        println!("  mcp servers (network egress / command surface):");
        for server in &info.mcp_servers {
            let detail = match (&server.url, &server.command) {
                (Some(url), _) => format!(" → egress {url}"),
                (None, Some(cmd)) => format!(" → runs `{cmd}`"),
                (None, None) => String::new(),
            };
            println!("    - {} ({}){detail}", server.name, server.transport);
        }
    }
    if !info.credentials.is_empty() {
        println!("  required credentials (secret access):");
        for cred in &info.credentials {
            let scopes = if cred.scopes.is_empty() {
                String::new()
            } else {
                format!(" scopes=[{}]", cred.scopes.join(", "))
            };
            println!(
                "    - {} ({}) → {}{scopes}",
                cred.name, cred.kind, cred.inject_as
            );
        }
    }
    if !info.plugins.is_empty() {
        println!("  plugins:");
        for plugin in &info.plugins {
            println!("    - {plugin}");
        }
    }
    if !info.ui_plugins.is_empty() {
        println!(
            "  UI plugins (code-execution requests): {}",
            info.ui_plugins.join(", ")
        );
    }
    for part in &info.active_proxy_plugins {
        let response_request = if part.requests.iter().any(|request| {
            matches!(
                request.name,
                ah_extensions::capability::CapabilityName::ToolArgumentsWrite
                    | ah_extensions::capability::CapabilityName::ResponseTextWrite
            )
        }) {
            "response-mutation"
        } else {
            "response-inspection"
        };
        println!(
            "  Active Proxy: {} (code-execution / {response_request} requests; grant-blocked, runtime unavailable)",
            part.id
        );
        // Serialize the same captured typed projection used by HTTP/catalog:
        // exact executable argv/digests, rules, scopes and ceilings remain visible.
        println!("{}", serde_json::to_string_pretty(part)?);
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
    let scope: ExtensionsScope = scope.into();
    if let Some(warning) = &outcome.trust_warning {
        eprintln!("warning: {warning}");
    }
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
                "trustWarning": outcome.trust_warning,
            }))
            .unwrap_or_default()
        );
        return;
    }
    println!(
        "Extension '{reference}' {verb} the [extensions] default set at the {} scope.",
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
