// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! Configuration management commands
use crate::config::Config;
use crate::rest_cli::RestTargetArgs;
use ah_config_types::policy_floor::{SecurityCriticalKey, SessionPolicy};
use ah_rest_api_contract::{ConfigReloadRequest, ConfigReloadResponse};
use anyhow::Result;
use clap::Subcommand;
use config_core::{load_all, paths};
use std::path::PathBuf;
use url::Url;

#[derive(Subcommand)]
pub enum ConfigCommands {
    /// Show current configuration values
    Show {
        /// Show configuration for specific key
        key: Option<String>,
        /// Show origin information for each value
        #[arg(long)]
        show_origin: bool,
    },
    /// Get the value of a configuration key
    Get {
        /// Configuration key to get
        key: String,
    },
    /// Set a configuration value
    Set {
        /// Configuration key to set
        key: String,
        /// Value to set
        value: String,
        /// Scope to set the value in (user, repo, repo-user)
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// Explain where a configuration value comes from
    Explain {
        /// Configuration key to explain
        key: String,
    },
    /// Reload server configuration without a restart (admin-gated).
    ///
    /// Calls `POST /api/v1/config/reload` and reports per-subsystem effects.
    /// The `marketplace` subsystem re-scans the signed registry + admin-managed
    /// offered set and reports the catalog diff (`added` / `removed`).
    Reload {
        #[command(flatten)]
        rest: RestTargetArgs,
        /// Restrict the reload to the named subsystem(s) (e.g. `marketplace`);
        /// repeatable. Reloads every subsystem when omitted.
        #[arg(long = "subsystem")]
        subsystem: Vec<String>,
    },
}

impl ConfigCommands {
    pub async fn run(self, global_config: Option<&str>) -> Result<()> {
        match self {
            ConfigCommands::Show { key, show_origin } => {
                show_config(key.as_deref(), show_origin, global_config).await
            }
            ConfigCommands::Get { key } => get_config_value(&key, global_config).await,
            ConfigCommands::Set { key, value, scope } => {
                set_config_value(&key, &value, &scope, global_config).await
            }
            ConfigCommands::Explain { key } => explain(Some(&key), None, global_config).await,
            ConfigCommands::Reload { .. } => anyhow::bail!(
                "internal: `ah config reload` must be dispatched with a loaded config"
            ),
        }
    }
}

/// Run `ah config reload [--subsystem <name>]`: POST the admin-gated general
/// config reload and print the per-subsystem effects. The `marketplace`
/// subsystem's contribution reports the re-scanned catalog plus the
/// `added` / `removed` diff (and any Extras transitioned to disabled).
pub async fn run_reload(
    rest: &RestTargetArgs,
    subsystems: &[String],
    json: bool,
    config: &Config,
) -> Result<()> {
    let target = rest.client(config)?;
    let body = ConfigReloadRequest {
        subsystems: (!subsystems.is_empty()).then(|| subsystems.to_vec()),
    };
    let resp: ConfigReloadResponse = target.post_json("/api/v1/config/reload", &body).await?;

    if json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }

    for (name, effect) in &resp.subsystems {
        println!("subsystem: {name}");
        if let Some(registry) = &effect.registry {
            println!("  registry: {registry}");
        }
        let catalog: Vec<String> = effect
            .catalog
            .iter()
            .map(|e| {
                if e.version.is_empty() {
                    e.name.clone()
                } else {
                    format!("{}@{}", e.name, e.version)
                }
            })
            .collect();
        println!("  catalog:  {}", catalog.join(", "));
        let fmt_diff = |entries: &[ah_rest_api_contract::ConfigReloadDiffEntry]| {
            entries
                .iter()
                .map(|e| format!("{}@{}", e.name, e.version))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !effect.diff.added.is_empty() {
            println!("  added:    {}", fmt_diff(&effect.diff.added));
        }
        if !effect.diff.removed.is_empty() {
            println!("  removed:  {}", fmt_diff(&effect.diff.removed));
        }
        if !effect.disabled.is_empty() {
            let disabled: Vec<String> = effect.disabled.iter().map(|d| d.name.clone()).collect();
            println!("  disabled: {}", disabled.join(", "));
        }
    }
    Ok(())
}

pub async fn run_positional(
    subcommand: Option<ConfigCommands>,
    key: Option<String>,
    value: Option<String>,
    delete: bool,
    show_origin: bool,
    user: bool,
    global_config: Option<&str>,
) -> Result<()> {
    if let Some(subcommand) = subcommand {
        return subcommand.run(global_config).await;
    }

    match (key, value, delete) {
        (None, None, false) => show_config(None, show_origin, global_config).await,
        (Some(key), None, false) => show_config(Some(&key), show_origin, global_config).await,
        (Some(key), Some(value), false) => {
            set_config_value(&key, &value, positional_write_scope(user), global_config).await
        }
        (Some(key), None, true) => {
            delete_config_value(&key, positional_write_scope(user), global_config).await
        }
        (None, Some(_), false) => anyhow::bail!("configuration value requires a key"),
        (None, _, true) => anyhow::bail!("--delete requires a configuration key"),
        (_, Some(_), true) => anyhow::bail!("--delete cannot be combined with a value"),
    }
}

fn positional_write_scope(_user: bool) -> &'static str {
    "user"
}

async fn show_config(
    key_filter: Option<&str>,
    show_origin: bool,
    config_file: Option<&str>,
) -> Result<()> {
    // The same resolution a command run here performs, including the
    // workspace's configuration source; the repository layers still come only
    // from `--repo` (see `crate::config::load_config`).
    let result = crate::config::load_config(None, config_file, None)?;
    let resolved = ResolvedView {
        json: &result.resolved_json,
        provenance: &result.provenance,
    };

    println!("Configuration:");
    if let Some(filter) = key_filter {
        // Show specific key
        if let Some(value) = get_nested_value(resolved.json, filter) {
            if show_origin {
                if let Some(scope) = resolved.provenance.winner.get(filter) {
                    println!("{}={} (from {})", filter, value, format_scope(*scope));
                } else {
                    println!("{}={}", filter, value);
                }
            } else {
                println!("{}={}", filter, value);
            }
        } else {
            println!("Configuration key '{}' not found", filter);
        }
    } else {
        // Show all configuration
        print_json_with_provenance(resolved.json, "", show_origin, resolved.provenance);
    }

    Ok(())
}

/// The two parts of a resolution `ah config show` and `ah config get` read.
struct ResolvedView<'a> {
    json: &'a serde_json::Value,
    provenance: &'a config_core::provenance::Provenance,
}

async fn get_config_value(key: &str, config_file: Option<&str>) -> Result<()> {
    let resolved = crate::config::load_config(None, config_file, None)?;

    if let Some(value) = get_nested_value(&resolved.resolved_json, key) {
        println!("{}", value);
    } else {
        println!("Configuration key '{}' not found", key);
        std::process::exit(1);
    }

    Ok(())
}

async fn set_config_value(
    key: &str,
    value: &str,
    scope: &str,
    config_file: Option<&str>,
) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    // Check if the key is enforced
    if resolved.provenance.enforced.contains(key) {
        anyhow::bail!(
            "Cannot set '{}': key is enforced by system configuration",
            key
        );
    }

    let parsed_value = parse_config_value(key, value)?;

    // Validate that the key exists in schema by trying to set it in a temp config
    let mut test_config = serde_json::json!({});
    config_core::merge::insert_dotted(
        &mut test_config,
        key,
        serde_json::Value::String(parsed_value.clone()),
    );

    if let Err(e) = config_core::loader::validate_against_schema(&test_config) {
        anyhow::bail!("Invalid configuration: {}", e);
    }

    let target = config_write_path(scope, &paths)?;
    // Every scope commits through the compare-and-swap path (Self-Hosted-Fleet
    // M9, `specs/Configuration.md` "Writing configuration files"): a concurrent
    // editor's change is never lost and the file's comments survive. The user
    // scope lands on the path `discover_paths` resolved from
    // `user-config-location` / `AH_USER_CONFIG_LOCATION` / `AH_HOME` (M8).
    write_config_value(&target, key, &parsed_value)?;

    println!(
        "Set {}={} in {} scope ({})",
        key,
        parsed_value,
        scope,
        target.display()
    );

    Ok(())
}

fn parse_config_value(key: &str, value: &str) -> Result<String> {
    if key == "rendezvous.url" {
        let url = Url::parse(value)
            .map_err(|err| anyhow::anyhow!("rendezvous.url must be a valid URL: {err}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            anyhow::bail!("rendezvous.url must use http or https");
        }
        if url.host_str().is_none() {
            anyhow::bail!("rendezvous.url must include a host");
        }
    }
    Ok(value.to_string())
}

fn config_write_path(scope: &str, paths: &config_core::paths::Paths) -> Result<PathBuf> {
    match scope {
        "user" => Ok(paths.user.clone()),
        "repo" => paths
            .repo
            .clone()
            .ok_or_else(|| anyhow::anyhow!("repo scope is unavailable outside a repository")),
        "repo-user" => paths
            .repo_user
            .clone()
            .ok_or_else(|| anyhow::anyhow!("repo-user scope is unavailable outside a repository")),
        "cli-config" => paths
            .cli_config
            .clone()
            .ok_or_else(|| anyhow::anyhow!("cli-config scope requires --config <path>")),
        other => anyhow::bail!(
            "unsupported config scope '{}'; expected user, repo, repo-user, or cli-config",
            other
        ),
    }
}

fn write_config_value(path: &std::path::Path, key: &str, value: &str) -> Result<()> {
    write_config_key(path, key, toml::Value::String(value.to_string()))
}

pub use config_core::writer::write_config_key;

async fn delete_config_value(key: &str, scope: &str, config_file: Option<&str>) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;
    if resolved.provenance.enforced.contains(key) {
        anyhow::bail!(
            "Cannot delete '{}': key is enforced by system configuration",
            key
        );
    }

    let target = config_write_path(scope, &paths)?;
    remove_config_value(&target, key)?;
    println!(
        "Deleted {} from {} scope ({})",
        key,
        scope,
        target.display()
    );
    Ok(())
}

/// Remove `key` from the file at `path`: a patch committed through the
/// compare-and-swap path, so comments, formatting and a concurrent change all
/// survive; it writes through a dotfiles-managed symlink instead of replacing
/// it. A missing file or key is an error and nothing is written.
fn remove_config_value(path: &std::path::Path, key: &str) -> Result<()> {
    config_core::writer::remove_config_key_cas(
        path,
        key,
        &config_core::writer::CasOptions::default(),
    )
    .map(|_| ())
}

/// `ah config --explain`, `ah config <key> --explain` and `ah config explain <key>`.
///
/// Resolves exactly as a command run here would — the repository discovered from
/// the working directory (unless `--repo` names one), the workspace detected
/// from it and that workspace's one configuration source — and reports the
/// key's provenance (when one is named), the workspace configuration source with
/// its origin, every layer's location and load outcome, and any legacy
/// `.ah/config.toml` that is present and not read.
pub async fn explain(
    key: Option<&str>,
    repo: Option<String>,
    config_file: Option<&str>,
) -> Result<()> {
    let discovered = match repo {
        Some(path) => Some(path),
        None => config_core::paths::discover_repo_root_from_cwd()
            .map(|root| root.to_string_lossy().into_owned()),
    };
    let resolved = crate::config::load_config(discovered.as_deref(), config_file, None)?;
    let mut out = String::new();
    if let Some(key) = key {
        out.push_str(&render_key_explain(
            key,
            &resolved.provenance,
            &resolved.conflicts,
            &|scope| layer_origin(&resolved, scope),
        ));
        out.push('\n');
    }
    out.push_str(&render_configuration_sources(&resolved));
    print!("{out}");
    Ok(())
}

/// Where the layer a resolution loaded at `scope` came from, when it has a
/// location: a file path, or the workspace file's source origin.
pub(crate) fn layer_origin(
    resolved: &crate::config::ConfigResult,
    scope: config_core::Scope,
) -> Option<String> {
    use config_core::Scope;
    let path = |path: &std::path::Path| path.display().to_string();
    match scope {
        Scope::System => Some(path(&resolved.paths.system)),
        Scope::User => Some(path(&resolved.paths.user)),
        Scope::Repo => resolved.paths.repo.as_deref().map(path),
        Scope::RepoUser => resolved.paths.repo_user.as_deref().map(path),
        Scope::CliConfig => resolved.paths.cli_config.as_deref().map(path),
        Scope::WorkspaceFile => resolved
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.source.layer())
            .map(|layer| layer.origin.clone()),
        Scope::DbWorkspace => resolved.db_workspace.as_ref().map(|layer| layer.origin()),
        Scope::BuiltIn => builtin_defaults_origin(resolved),
        Scope::DbOrg | Scope::DbTeam | Scope::DbRepo | Scope::Env | Scope::Flags => None,
    }
}

/// Where the built-in defaults layer came from: the built-in Extensions that
/// declared a default enablement, each with its `ah-lib://` reference and the
/// overlay-chain tier it resolved from.
fn builtin_defaults_origin(resolved: &crate::config::ConfigResult) -> Option<String> {
    (!resolved.builtin_defaults.is_empty()).then(|| {
        let listed: Vec<&str> =
            resolved.builtin_defaults.iter().map(|(_, origin)| origin.as_str()).collect();
        format!("built-in Extension defaults: {}", listed.join(", "))
    })
}

/// The workspace configuration source and every layer's location and load
/// outcome, for `ah config --explain`.
fn render_configuration_sources(resolved: &crate::config::ConfigResult) -> String {
    use config_core::Scope;
    use std::fmt::Write as _;
    let mut out = String::new();
    match &resolved.workspace {
        Some(workspace) => {
            out.push_str(&crate::workspace_cmd::render_workspace_source(workspace));
        }
        None => {
            let _ = writeln!(out, "Workspace: (none detected from the working directory)");
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "Configuration layers (lowest precedence first):");
    for scope in Scope::ALL {
        let status = if let Some(error) = resolved.layer_errors.iter().find(|e| e.scope == *scope) {
            format!("NOT LOADED: {error}")
        } else {
            match (*scope, layer_origin(resolved, *scope)) {
                (Scope::WorkspaceFile, Some(origin)) => format!(
                    "{origin} (loaded; trust: {})",
                    resolved.provenance.trust_tier(Scope::WorkspaceFile)
                ),
                (Scope::WorkspaceFile, None) => "(no workspace file loaded)".to_string(),
                (Scope::BuiltIn, Some(origin)) => format!("{origin} (loaded)"),
                (Scope::BuiltIn, None) => {
                    "(no built-in Extension declares a default enablement)".to_string()
                }
                (Scope::DbWorkspace, _) => match &resolved.db_workspace {
                    Some(layer) => layer.describe(),
                    None => {
                        "(none: the workspace has no enrolled identity to key it by)".to_string()
                    }
                },
                (_, Some(origin)) => {
                    let present = std::path::Path::new(&origin).exists();
                    format!("{origin} ({})", if present { "loaded" } else { "absent" })
                }
                (scope, None) if scope.is_database() => {
                    "(database layer; injected only when a server supplies it)".to_string()
                }
                (Scope::Env, None) => "AH_* environment variables".to_string(),
                (Scope::Flags, None) => "command-line flags".to_string(),
                (_, None) => "(not configured for this invocation)".to_string(),
            }
        };
        let _ = writeln!(out, "  {}: {status}", format_scope(*scope));
    }
    let (_, reason) =
        config_core::paths::resolve_user_config_path_with_reason(&resolved.paths.system);
    let stranded = config_core::paths::stranded_platform_user_config(&resolved.paths.user, &reason);
    out.push_str(&render_user_config_location(
        &resolved.paths.user,
        &reason,
        stranded.as_deref(),
        &resolved.provenance,
    ));
    out
}

/// The `user-config-location` section of `ah config --explain`
/// (`specs/Configuration.md` §"Choosing the user configuration location"):
/// the resolved user file with the reason it was chosen, the per-platform file
/// a location switch left behind (if it still holds settings), and every
/// non-system layer that set the key — which never influences where the user
/// layer is read from. Pure, so the rendering is testable without touching
/// the process environment.
fn render_user_config_location(
    user_path: &std::path::Path,
    reason: &config_core::paths::UserConfigLocationReason,
    stranded: Option<&std::path::Path>,
    provenance: &config_core::provenance::Provenance,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "User configuration file: {} ({reason})",
        user_path.display()
    );
    if let Some(stranded) = stranded {
        let _ = writeln!(
            out,
            "  note: {} still holds settings but is no longer read; move what you need \
             into the file above",
            stranded.display()
        );
    }
    // The system layer is where the key is honored, and the environment layer
    // is `AH_USER_CONFIG_LOCATION` itself; every other layer is ignored.
    let ignored = provenance.changes.get(USER_CONFIG_LOCATION_KEY).into_iter().flatten().filter(
        |(scope, _)| !matches!(scope, config_core::Scope::System | config_core::Scope::Env),
    );
    for (scope, value) in ignored {
        let _ = writeln!(
            out,
            "  ignored: {USER_CONFIG_LOCATION_KEY} = {value} in the {} layer: \
             `{USER_CONFIG_LOCATION_KEY}` is only honored at system scope",
            format_scope(*scope)
        );
    }
    out
}

/// The system-scope key that selects the user configuration file.
const USER_CONFIG_LOCATION_KEY: &str = "user-config-location";

/// Render the human-readable `ah config <key> --explain` report from an
/// already-resolved configuration. Pure (no IO) so it can be exercised over
/// injected database layers in tests (CFG6). Beyond the file-only fields
/// (winning scope, enforcement status, change history) it surfaces, for a
/// database-sourced key, the winning **database layer** and its **owning
/// fragment**, the explicit **pin state** (and the scope that bound the pin),
/// any overrides a pin **dropped**, and any **database-repo vs in-tree-repo
/// conflict warning** recorded during resolution.
#[cfg(test)]
fn render_explain(key: &str, resolved: &config_core::Resolved) -> String {
    render_key_explain(key, &resolved.provenance, &resolved.conflicts, &|_| None)
}

/// [`render_explain`] over the parts of a resolution, with `origin` naming where
/// the winning layer came from (a file, or the workspace file's source).
fn render_key_explain(
    key: &str,
    prov: &config_core::provenance::Provenance,
    conflicts: &[config_core::ConflictRecord],
    origin: &dyn Fn(config_core::Scope) -> Option<String>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    let Some(scope) = prov.winner.get(key).copied() else {
        let _ = writeln!(out, "Configuration key '{key}' not found");
        return out;
    };

    let _ = writeln!(out, "Configuration key: {key}");
    let _ = writeln!(out, "Winning scope: {}", format_scope(scope));
    if let Some(origin) = origin(scope) {
        let _ = writeln!(out, "Winning layer: {origin}");
    }

    // Database layer + owning fragment for a database-sourced winning value.
    if scope.is_database() {
        let _ = writeln!(
            out,
            "Database layer: {} (value sourced from the configuration database)",
            format_scope(scope)
        );
        match prov.fragment.get(key) {
            Some(fragment) => {
                let _ = writeln!(out, "Owning fragment: {fragment}");
            }
            None => {
                let _ = writeln!(out, "Owning fragment: (unnamed)");
            }
        }
    }

    // Explicit pin state (naming the scope whose pin bound the key), plus the
    // legacy ENFORCED status line for backward compatibility.
    if prov.enforced.contains(key) {
        match prov.pinned_by.get(key).copied() {
            Some(pin) => {
                let _ = writeln!(
                    out,
                    "Pin state: PINNED by {} (cannot be overridden by higher scopes)",
                    format_scope(pin)
                );
            }
            None => {
                let _ = writeln!(out, "Pin state: PINNED (cannot be overridden)");
            }
        }
        let _ = writeln!(out, "Status: ENFORCED (cannot be overridden)");
    } else {
        let _ = writeln!(out, "Pin state: not pinned");
    }

    if let Some(changes) = prov.changes.get(key) {
        let _ = writeln!(out, "Change history:");
        for (change_scope, value) in changes {
            let _ = writeln!(out, "  {}: {}", format_scope(*change_scope), value);
        }
    }

    // Overrides discarded by a foundational pin (requested vs effective).
    if let Some(dropped) = prov.dropped.get(key) {
        if !dropped.is_empty() {
            let _ = writeln!(out, "Dropped overrides (masked by a pin):");
            for (dscope, value) in dropped {
                let _ = writeln!(
                    out,
                    "  {} requested {value} (dropped)",
                    format_scope(*dscope)
                );
            }
        }
    }

    // Security-critical keys: what the monotonic policy floor made of that
    // history (RAR2: the intersection of `repo.llm-policy.allowed-*`, a rejected
    // untrusted widening, an ignored untrusted routing attribute). The same
    // provenance and the same floor `--explain-security` reports, for one key.
    if let ah_config_types::policy_floor::KeyClass::SecurityCritical(security_key) =
        ah_config_types::policy_floor::classify_key(key)
    {
        // SDS7: a data-source key is templated by its source, so the launch
        // floor's sweep (one row per literal key) has no row for it. Its
        // layers are folded by `DataAccessPolicy::from_layers`, which the
        // daemon and the launcher log the ignored relaxations of.
        if security_key.dotted().contains('*') {
            let _ = writeln!(
                out,
                "Security-critical: yes (data-source policy: repository and workspace layers \
                 may only narrow it)"
            );
        } else {
            let report = crate::security_floor::evaluate(prov, SessionPolicy::from_env());
            let rows = crate::security_floor::explain_rows(&report);
            if let Some(row) = rows.iter().find(|row| row.key == security_key.dotted()) {
                let _ = writeln!(out, "Security-critical: yes (monotonic policy floor)");
                let _ = writeln!(
                    out,
                    "  constrained effective value: {}",
                    row.effective
                        .as_deref()
                        .unwrap_or("(none — no scope set it, or the launch is refused)")
                );
                if let Some(note) = &row.note {
                    let _ = writeln!(out, "  {note}");
                }
            }
        }
    }

    // Database-repo vs in-tree-repo conflict warning.
    for c in conflicts.iter().filter(|c| c.key == key) {
        let _ = writeln!(
            out,
            "WARNING: database-repo override shadows the in-tree repo value"
        );
        let _ = writeln!(
            out,
            "  {} value: {}",
            format_scope(c.winning_scope),
            c.db_value
        );
        let _ = writeln!(
            out,
            "  {} value: {}",
            format_scope(c.shadowed_scope),
            c.in_tree_value
        );
        if let Some(frag) = &c.fragment {
            let _ = writeln!(out, "  from fragment: {frag}");
        }
        if let Some(pin) = c.pinned_by {
            let _ = writeln!(out, "  pinned by: {}", format_scope(pin));
        }
    }

    out
}

fn get_nested_value(json: &serde_json::Value, path: &str) -> Option<String> {
    let mut current = json;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(format!("{}", current))
}

fn get_nested_json<'a>(json: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut current = json;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

/// The security-critical key set surfaced by `ah config --explain-security`
/// (Configuration.md §"Security-critical keys and the monotonic policy floor").
///
/// TPWI **M17** replaced the hand-written list that used to live here with the
/// closed set declared in [`SecurityCriticalKey`]. The list and the floor were two
/// places a key had to be registered, and only one of them was enforced by the
/// compiler — a key added to the floor and forgotten here was simply invisible in
/// the report. Now there is one declaration: `SecurityCriticalKey::ALL` is emitted
/// from the same macro invocation as the variants, their dotted spellings, their
/// lattice classifications and their grant-floor rules.
fn security_critical_keys() -> Vec<&'static str> {
    SecurityCriticalKey::ALL.iter().map(|key| key.dotted()).collect()
}

/// Whether the layer a resolution loaded at `scope` is untrusted for a
/// security-critical key: repo, repo-user, or a workspace file whose loaded
/// revision is not the enrolled one. Such a layer may only *narrow* a
/// security-critical value; a relaxation is ignored/clamped.
///
/// Asked of the provenance rather than of the scope, because the workspace
/// file's tier belongs to the revision that was loaded.
fn is_untrusted_layer(
    prov: &config_core::provenance::Provenance,
    scope: config_core::Scope,
) -> bool {
    prov.trust_tier(scope) == ah_config_types::policy_floor::ConfigScopeTier::Untrusted
}

/// `ah config --explain-security`: print, for every security-critical key, the
/// requested value, the scope that requested it, whether that scope is permitted
/// to set it, and the effective constrained value — and, for the `[branch]`
/// lifecycle hooks, whether consent was granted. See Configuration.md.
pub async fn explain_security(repo: Option<String>, config_file: Option<&str>) -> Result<()> {
    // TPWI **M18**, discharging M17 residual 2. With no `--repo`,
    // `config_core::paths::discover_paths` reads no repository layer at all, so the one
    // audit surface an operator would point at a freshly cloned repository showed
    // nothing from it. M17's launch gate already resolved the root itself — because a
    // gate that can be bypassed by omitting a flag is not a gate — and the walk now
    // lives in `config-core` next to `discover_paths` so the gate and the report cannot
    // disagree about which repository they are describing.
    //
    // An explicit `--repo` still wins: discovery is a default, not an override.
    let discovered = match repo {
        Some(path) => Some(path),
        None => config_core::paths::discover_repo_root_from_cwd()
            .map(|root| root.to_string_lossy().into_owned()),
    };
    let resolved = crate::config::load_config(discovered.as_deref(), config_file, None)?;
    let json = &resolved.resolved_json;
    let prov = &resolved.provenance;
    let conflicts = &resolved.conflicts;

    // Hook execution and resource lifecycle recovery share the daemon database.
    // Reading consent from the legacy local state DB would make this report
    // disagree with the production branch path after the ledger unification.
    let db = ah_local_db::Database::open_daemon_default().await.ok();

    // Precompute the consent outcome for the `[branch]` lifecycle hooks so the
    // renderer below stays pure and unit-testable over injected DB layers.
    let mut consent: std::collections::HashMap<&'static str, HookConsent> = Default::default();
    for key in ["branch.pre-create", "branch.post-create"] {
        let requested = get_nested_json(json, key);
        let winner = prov.winner.get(key).copied();
        let state = if requested.is_none() {
            HookConsent::Unknown
        } else if !winner.is_some_and(|scope| is_untrusted_layer(prov, scope)) {
            HookConsent::Trusted
        } else if let (Some(db), Some(value)) = (db.as_ref(), requested) {
            let scope_tag = format_scope(winner.expect("winner present"));
            match branch_hook_consented(db, key, value, scope_tag).await {
                Ok(true) => HookConsent::Granted,
                Ok(false) => HookConsent::NotGranted,
                Err(_) => HookConsent::Unknown,
            }
        } else {
            HookConsent::Unknown
        };
        consent.insert(key, state);
    }

    // The session policy is read ONCE, here, from the executor-propagated
    // marker. `--explain-security` must report the floor the next launch would
    // actually apply, so the report is grant-aware rather than a static table.
    let session = SessionPolicy::from_env();
    print!(
        "{}",
        render_explain_security(
            json,
            prov,
            conflicts,
            &consent,
            session,
            &resolved.layer_errors,
            discovered.as_deref(),
        )
    );
    Ok(())
}

/// Precomputed consent outcome for a `[branch]` lifecycle hook, so the pure
/// `--explain-security` renderer does not need the async consent store.
#[derive(Clone, Copy)]
enum HookConsent {
    /// Trusted introducing scope — runs without consent.
    Trusted,
    /// Consent persisted for the exact command text.
    Granted,
    /// Untrusted scope and no persisted consent — refused (fail-closed).
    NotGranted,
    /// Consent store unavailable / indeterminate.
    Unknown,
}

/// Render the `ah config --explain-security` report. Pure (no IO): the async
/// consent lookups are precomputed into `consent`. Extended for CFG6 to cover
/// the database scopes — for a database-sourced security-critical key it names
/// the winning **database layer** and **owning fragment**, and it surfaces any
/// would-be override a pin **dropped** (requested vs effective) plus any
/// database-repo vs in-tree-repo conflict — so a dropped override is auditable.
fn render_explain_security(
    json: &serde_json::Value,
    prov: &config_core::provenance::Provenance,
    conflicts: &[config_core::ConflictRecord],
    consent: &std::collections::HashMap<&'static str, HookConsent>,
    session: SessionPolicy,
    layer_errors: &[config_core::LayerLoadError],
    repo_root: Option<&str>,
) -> String {
    use std::fmt::Write as _;
    let floor = crate::security_floor::evaluate(prov, session);
    let floor_rows = crate::security_floor::explain_rows(&floor);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Security-critical configuration (effective after the monotonic policy floor):"
    );
    let _ = writeln!(
        out,
        "session: {}",
        match session.grant {
            ah_config_types::session_trust::ThirdPartyGrantPresence::Present =>
                "THIRD-PARTY BYOS GRANT in force (the grant floor is applied last and cannot be relaxed)",
            ah_config_types::session_trust::ThirdPartyGrantPresence::Absent =>
                "no third-party grant",
        }
    );
    // TPWI M18 (M17 residual 2): name the repository the report actually read, so an
    // operator can tell "this repository sets nothing" from "the tool never looked at
    // a repository". Those two were indistinguishable before, which is exactly what
    // made the audit surface dishonest by default.
    let _ = writeln!(
        out,
        "repository: {}",
        repo_root.unwrap_or("(none discovered from the working directory)")
    );
    // TPWI M18 (M17 residual 3): a layer that was present and could not contribute is
    // reported here rather than dropped. Printed BEFORE the key table, because every
    // row below is a statement about a merged document this layer is missing from.
    if layer_errors.is_empty() {
        let _ = writeln!(out, "layers: all present layers loaded");
    } else {
        for error in layer_errors {
            let _ = writeln!(out, "LAYER NOT LOADED: {error}");
        }
    }
    let _ = writeln!(out);

    for key in security_critical_keys() {
        let key = &key;
        let merged = get_nested_json(json, key);
        let winner = prov.winner.get(*key).copied();
        let enforced = prov.enforced.contains(*key);
        let row = floor_rows.iter().find(|row| row.key == *key);

        let _ = writeln!(out, "{key}:");

        // TPWI M17: the three columns the deliverable names, printed as three
        // separate lines so a silent downgrade is visible rather than inferable.
        // `requested value` is what the winning scope asked for; `effective
        // value` is what survives the monotonic lattice and the enforced floor.
        // They are the same line only when nothing constrained the key.
        match row.and_then(|row| row.requested.as_deref()) {
            Some(requested) => {
                let _ = writeln!(out, "  requested value: {requested}");
            }
            None => {
                let _ = writeln!(out, "  requested value: (no scope set it)");
            }
        }
        match row.and_then(|row| row.requesting_scope.as_deref()) {
            Some(scope) => {
                let _ = writeln!(out, "  requesting scope: {scope}");
            }
            None => {
                let _ = writeln!(out, "  requesting scope: (default)");
            }
        }
        match row.and_then(|row| row.effective.as_deref()) {
            Some(effective) => {
                let _ = writeln!(out, "  constrained effective value: {effective}");
            }
            None if row.is_some_and(|row| row.note.is_some()) => {
                // A refused key has NO effective value. Printing the requested
                // one here would be the fail-open shape in report form.
                let _ = writeln!(
                    out,
                    "  constrained effective value: (none — the launch is refused)"
                );
            }
            None => match merged {
                Some(value) => {
                    let _ = writeln!(
                        out,
                        "  constrained effective value: {value} (schema default)"
                    );
                }
                None => {
                    let _ = writeln!(out, "  constrained effective value: (unset)");
                }
            },
        }
        if let Some(note) = row.and_then(|row| row.note.as_deref()) {
            let _ = writeln!(out, "  floor: {note}");
        }

        // Neither a schema default nor a scope-requested value: say so once and
        // move on. Written as one positive predicate rather than a negated
        // `is_some_and`, which clippy correctly flags as a simplifiable double
        // negative (and which reads as the opposite of what it means).
        let requested = merged;
        let nothing_at_all =
            requested.is_none() && row.map(|row| row.requested.is_none()).unwrap_or(true);
        if nothing_at_all {
            let _ = writeln!(out, "  effective value: (unset)");
            let _ = writeln!(out);
            continue;
        }
        if let Some(value) = requested {
            let _ = writeln!(out, "  effective value: {value}");
        }
        match winner {
            Some(scope) => {
                let _ = writeln!(out, "  introducing scope: {}", format_scope(scope));
                let permitted = !is_untrusted_layer(prov, scope);
                if permitted {
                    let _ = writeln!(out, "  scope permitted to set it: yes");
                } else {
                    let _ = writeln!(
                        out,
                        "  scope permitted to set it: UNTRUSTED (repo, repo-user and an unenrolled workspace-file revision may only narrow; a relaxation is clamped)"
                    );
                }
                if scope.is_database() {
                    let _ = writeln!(out, "  database layer: {}", format_scope(scope));
                    if let Some(frag) = prov.fragment.get(*key) {
                        let _ = writeln!(out, "  owning fragment: {frag}");
                    }
                }
            }
            None => {
                let _ = writeln!(out, "  introducing scope: (default)");
            }
        }
        if enforced {
            match prov.pinned_by.get(*key).copied() {
                Some(pin) => {
                    let _ = writeln!(
                        out,
                        "  status: ENFORCED (pinned by {}; cannot be overridden by lower scopes)",
                        format_scope(pin)
                    );
                }
                None => {
                    let _ = writeln!(
                        out,
                        "  status: ENFORCED (cannot be overridden by lower scopes)"
                    );
                }
            }
        }

        // Overrides discarded by a foundational pin: the requested value never
        // took effect. This is the auditable "pin dropped an override" surface.
        if let Some(dropped) = prov.dropped.get(*key) {
            for (dscope, value) in dropped {
                let _ = writeln!(
                    out,
                    "  requested override dropped by pin: {} requested {value} (not applied)",
                    format_scope(*dscope)
                );
            }
        }

        // Database-repo vs in-tree-repo conflict for this key.
        for c in conflicts.iter().filter(|c| &c.key == key) {
            let _ = writeln!(
                out,
                "  WARNING: {} value {} shadows in-tree {} value {}",
                format_scope(c.winning_scope),
                c.db_value,
                format_scope(c.shadowed_scope),
                c.in_tree_value
            );
        }

        // Branch lifecycle hooks additionally report consent state.
        if *key == "branch.pre-create" || *key == "branch.post-create" {
            match consent.get(*key).copied().unwrap_or(HookConsent::Unknown) {
                HookConsent::Trusted => {
                    let _ = writeln!(out, "  consent: trusted scope — runs without consent");
                }
                HookConsent::Granted => {
                    let _ = writeln!(out, "  consent: GRANTED (persisted for this command text)");
                }
                HookConsent::NotGranted => {
                    let _ = writeln!(
                        out,
                        "  consent: NOT GRANTED — hook is refused (fail-closed) until consented"
                    );
                }
                HookConsent::Unknown => {
                    let _ = writeln!(out, "  consent: unknown (consent store unavailable)");
                }
            }
        }
        let _ = writeln!(out);
    }

    // TPWI M18 deliverables 7 and 8. The credential-storage outcome is reported
    // separately from the key table because it is not a per-key lattice answer: the
    // mode, the requesting scope's trust tier and the explicit acknowledgement compose
    // into one decision, and the *wording* the product is licensed to use follows from
    // it. Printing the mode and leaving the wording to a UI author is how "the agent
    // process cannot read the credential" gets said about a session where it is false.
    {
        use ah_config_types::credential_storage::{claim_for, resolve_credential_storage};
        let request = crate::security_floor::credential_storage_request_from_provenance(prov);
        let _ = writeln!(out, "credential isolation:");
        match resolve_credential_storage(&request, session) {
            Ok(mode) => {
                let _ = writeln!(out, "  effective credential storage: {mode}");
                let _ = writeln!(
                    out,
                    "  agent process can read the credential: {}",
                    mode.agent_can_read_the_credential()
                );
                let _ = writeln!(out, "  user-facing claim: {}", claim_for(mode).text());
            }
            Err(refusal) => {
                // A refused credential-storage configuration has NO effective mode.
                // Printing the requested one here would be the fail-open shape in
                // report form, which is the defect M16 recorded as census row LP04.
                let _ = writeln!(
                    out,
                    "  effective credential storage: (none — the launch is refused)"
                );
                let _ = writeln!(out, "  REFUSED ({}): {refusal}", refusal.id());
            }
        }
        let _ = writeln!(out);
    }
    out
}

/// Look up whether the exact branch-hook command text (from the given scope) was
/// consented, reconstructing the same command-text key `resolve_branch_hook`
/// persisted.
async fn branch_hook_consented(
    db: &ah_local_db::Database,
    hook_key: &str,
    value: &serde_json::Value,
    scope_tag: &str,
) -> anyhow::Result<bool> {
    let hook: ah_config_types::branch::CommandHook = serde_json::from_value(value.clone())?;
    let command_text = hook.audit_repr();
    let store = ah_local_db::HookConsentStore::new(db.pool());
    Ok(store.is_consented(hook_key, &command_text, scope_tag).await?)
}

fn print_json_with_provenance(
    json: &serde_json::Value,
    prefix: &str,
    show_origin: bool,
    provenance: &config_core::provenance::Provenance,
) {
    match json {
        serde_json::Value::Object(obj) => {
            for (key, value) in obj {
                let full_key = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{}.{}", prefix, key)
                };
                print_json_with_provenance(value, &full_key, show_origin, provenance);
            }
        }
        _ => {
            if show_origin {
                if let Some(scope) = provenance.winner.get(prefix) {
                    println!("{}={} (from {})", prefix, json, format_scope(*scope));
                } else {
                    println!("{}={}", prefix, json);
                }
            } else {
                println!("{}={}", prefix, json);
            }
        }
    }
}

fn format_scope(scope: config_core::Scope) -> &'static str {
    match scope {
        config_core::Scope::BuiltIn => "built-in",
        config_core::Scope::System => "system",
        config_core::Scope::DbOrg => "db-org",
        config_core::Scope::DbTeam => "db-team",
        config_core::Scope::WorkspaceFile => "workspace-file",
        config_core::Scope::User => "user",
        config_core::Scope::DbWorkspace => "db-workspace",
        config_core::Scope::Repo => "repo",
        config_core::Scope::DbRepo => "db-repo",
        config_core::Scope::RepoUser => "repo-user",
        config_core::Scope::Env => "environment",
        config_core::Scope::CliConfig => "cli-config",

        config_core::Scope::Flags => "command-line",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, previous }
        }

        fn remove(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            unsafe {
                std::env::remove_var(key);
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn config_set_rendezvous_url_writes_user_config() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let xdg_config_home = temp.path().join("xdg-config");
        // On Windows the user config dir is resolved from %APPDATA% when
        // ~/.config does not exist, so isolate APPDATA as well.
        let appdata = temp.path().join("appdata");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&appdata)?;
        let _ah_home = EnvGuard::remove("AH_HOME");
        let _home = EnvGuard::set("HOME", &home);
        let _xdg_config_home = EnvGuard::set("XDG_CONFIG_HOME", &xdg_config_home);
        let _appdata = EnvGuard::set("APPDATA", &appdata);

        let expected_config_path = config_core::paths::discover_paths(None).user;
        assert!(
            expected_config_path.starts_with(&xdg_config_home)
                || expected_config_path.starts_with(&home)
                || expected_config_path.starts_with(&appdata),
            "user config path should come from temp HOME/config env, got {}",
            expected_config_path.display()
        );

        set_config_value(
            "rendezvous.url",
            "https://rendezvous.example.com",
            "user",
            None,
        )
        .await?;

        let content = std::fs::read_to_string(&expected_config_path)?;
        assert!(
            content.contains("[rendezvous]"),
            "config should contain a rendezvous table: {content}"
        );
        assert!(
            content.contains("url = \"https://rendezvous.example.com\""),
            "config should contain the rendezvous URL: {content}"
        );

        let paths = config_core::paths::discover_paths(None);
        let resolved = config_core::load_all(&paths, None)?;
        assert_eq!(
            resolved.json.pointer("/rendezvous/url").and_then(serde_json::Value::as_str),
            Some("https://rendezvous.example.com")
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn config_set_rejects_invalid_rendezvous_url() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("home");
        let xdg_config_home = temp.path().join("xdg-config");
        std::fs::create_dir_all(&home)?;
        let _ah_home = EnvGuard::remove("AH_HOME");
        let _home = EnvGuard::set("HOME", &home);
        let _xdg_config_home = EnvGuard::set("XDG_CONFIG_HOME", &xdg_config_home);

        let err = set_config_value("rendezvous.url", "not-a-url", "user", None)
            .await
            .expect_err("invalid rendezvous URL should fail");
        assert!(
            err.to_string().contains("rendezvous.url must be a valid URL"),
            "unexpected error: {err}"
        );
        Ok(())
    }

    // ---- CFG6: explainability + conformance across database scopes ----------

    use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};

    /// Paths whose files all point at non-existent temp entries, so a resolve
    /// is driven purely by the injected database layers (+ any explicit repo
    /// file the caller writes).
    fn empty_paths(dir: &std::path::Path) -> Paths {
        Paths {
            system: dir.join("system.toml"),
            user: dir.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        }
    }

    /// CFG6: `ah config <key> --explain` reports the winning DB layer, the
    /// owning fragment, and the pin state for a database-sourced key.
    /// Self-Hosted-Fleet M9: `ah config set` (every scope) and `ah config
    /// --delete` commit format-preserving patches through the compare-and-swap
    /// writer. Comments and unrelated keys survive both, and an edit an editor
    /// makes inside the race window is kept.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_set_and_delete_keep_comments_and_a_concurrent_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# repo settings\nui = \"tui\" # keep\n\n[repo]\n# the runner\ntask-runner = \"make\"\n",
        )
        .unwrap();

        config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || write_config_value(&path, "repo.task-runner", "just"),
        )
        .expect("set");
        let text = std::fs::read_to_string(&path).unwrap();
        for kept in [
            "# repo settings",
            "ui = \"tui\" # keep",
            "# the runner",
            "# from an editor",
        ] {
            assert!(text.contains(kept), "set lost `{kept}`:\n{text}");
        }
        assert!(text.contains("task-runner = \"just\""), "{text}");

        remove_config_value(&path, "editor.theirs").expect("delete");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("theirs"), "{text}");
        for kept in ["# repo settings", "ui = \"tui\" # keep", "# the runner"] {
            assert!(text.contains(kept), "delete lost `{kept}`:\n{text}");
        }
        let missing = remove_config_value(&path, "editor.theirs").unwrap_err().to_string();
        assert!(missing.contains("not found"), "{missing}");
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_explain_reports_db_layer_fragment_and_pin() {
        let temp = tempfile::tempdir().unwrap();
        let injected = vec![InjectedLayer::with_fragment_and_pins(
            Scope::DbOrg,
            serde_json::json!({ "org-authority": "strict" }),
            "org",
            ["org-authority".to_string()],
        )];
        let resolved = load_all_with_injected(&empty_paths(temp.path()), None, &injected).unwrap();

        let out = render_explain("org-authority", &resolved);

        assert!(
            out.contains("Winning scope: db-org"),
            "explain must report the winning DB layer:\n{out}"
        );
        assert!(
            out.contains("Database layer: db-org"),
            "explain must name the database layer:\n{out}"
        );
        assert!(
            out.contains("Owning fragment: org"),
            "explain must name the owning fragment:\n{out}"
        );
        assert!(
            out.contains("Pin state: PINNED by db-org"),
            "explain must report the pin state and binding scope:\n{out}"
        );
    }

    /// RAR2: `ah config <key> --explain` shows the policy floor's provenance for
    /// the repository LLM policy keys — the intersection, the rejected untrusted
    /// widening (key, scope, rejected entries), the ignored untrusted routing
    /// attribute, and a trusted pin with the override it dropped.
    #[test]
    #[serial_test::serial(env)]
    fn test_explain_reports_repo_llm_policy_floor_provenance() {
        let temp = tempfile::tempdir().unwrap();
        let injected = vec![
            InjectedLayer::with_fragment_and_pins(
                Scope::DbOrg,
                serde_json::json!({ "repo": { "llm-policy": {
                    "allowed-accounts": ["corp-a-1", "corp-a-2"],
                } } }),
                "org",
                ["repo.llm-policy.allowed-accounts".to_string()],
            ),
            InjectedLayer::new(
                Scope::DbWorkspace,
                serde_json::json!({ "repo": { "llm-policy": {
                    "allowed-providers": ["anthropic"],
                    "classification": "proprietary",
                } } }),
            ),
            InjectedLayer::new(
                Scope::Repo,
                serde_json::json!({ "repo": { "llm-policy": {
                    "allowed-providers": ["anthropic", "google"],
                    "allowed-accounts": ["personal-1"],
                    "classification": "open-source",
                } } }),
            ),
        ];
        let resolved = load_all_with_injected(&empty_paths(temp.path()), None, &injected).unwrap();

        let providers = render_explain("repo.llm-policy.allowed-providers", &resolved);
        for needle in [
            "Security-critical: yes (monotonic policy floor)",
            "constrained effective value: [\"anthropic\"]",
            "WIDENING REJECTED",
            "repo.llm-policy.allowed-providers",
            "untrusted repo scope",
            "db-workspace",
            "\"google\"",
        ] {
            assert!(
                providers.contains(needle),
                "missing {needle:?}:\n{providers}"
            );
        }

        let classification = render_explain("repo.llm-policy.classification", &resolved);
        assert!(
            classification.contains("constrained effective value: \"proprietary\"")
                && classification.contains("IGNORED: the untrusted repo scope"),
            "{classification}"
        );

        let accounts = render_explain("repo.llm-policy.allowed-accounts", &resolved);
        assert!(
            accounts.contains("Pin state: PINNED by db-org")
                && accounts.contains("repo requested [\"personal-1\"] (dropped)")
                && accounts.contains("constrained effective value: [\"corp-a-1\", \"corp-a-2\"]"),
            "{accounts}"
        );

        // Negative control: an ordinary key gets no floor block.
        let ordinary = render_explain("org-authority", &resolved);
        assert!(!ordinary.contains("Security-critical"), "{ordinary}");
    }

    /// CFG6: `ah config --explain-security` reports requested vs effective
    /// values across the database scopes, including a would-be override that a
    /// database pin dropped.
    #[test]
    #[serial_test::serial(env)]
    fn test_explain_security_covers_db_scopes() {
        let temp = tempfile::tempdir().unwrap();
        // In-tree repo file tries to RELAX a security-critical key.
        let repo_path = temp.path().join("repo.toml");
        std::fs::write(&repo_path, "[sandbox]\nallow-network = true\n").unwrap();
        let paths = Paths {
            system: temp.path().join("system.toml"),
            user: temp.path().join("user.toml"),
            repo: Some(repo_path),
            repo_user: None,
            cli_config: None,
        };

        // The org fragment pins `sandbox.allow-network = false` from a
        // foundational (DbOrg) scope, so the repo relaxation is dropped.
        let injected = vec![InjectedLayer::with_fragment_and_pins(
            Scope::DbOrg,
            serde_json::json!({ "sandbox": { "allow-network": false } }),
            "org",
            ["sandbox.allow-network".to_string()],
        )];
        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // The org pin wins: the effective value is the pinned one.
        assert_eq!(
            resolved.json.pointer("/sandbox/allow-network"),
            Some(&serde_json::Value::Bool(false)),
            "the org pin must win over the repo relaxation"
        );
        // The dropped override is captured in provenance.
        let dropped = resolved.provenance.dropped.get("sandbox.allow-network");
        assert!(
            dropped.is_some_and(|d| d
                .iter()
                .any(|(s, v)| *s == Scope::Repo && v == &serde_json::Value::Bool(true))),
            "the repo relaxation must be recorded as a dropped override: {:?}",
            resolved.provenance.dropped
        );

        let consent: std::collections::HashMap<&'static str, HookConsent> = Default::default();
        let out = render_explain_security(
            &resolved.json,
            &resolved.provenance,
            &resolved.conflicts,
            &consent,
            // These two fixtures are about the PIN mechanism, not the
            // third-party floor, so they fix the session policy explicitly
            // rather than letting an inherited `AH_THIRD_PARTY_GRANT` decide.
            SessionPolicy::UNRESTRICTED,
            &resolved.layer_errors,
            None,
        );

        assert!(
            out.contains("sandbox.allow-network:"),
            "explain-security must list the key:\n{out}"
        );
        assert!(
            out.contains("effective value: false"),
            "explain-security must report the effective (pinned) value:\n{out}"
        );
        assert!(
            out.contains("database layer: db-org") && out.contains("owning fragment: org"),
            "explain-security must attribute a DB-sourced key to its layer/fragment:\n{out}"
        );
        assert!(
            out.contains("requested override dropped by pin: repo requested true"),
            "explain-security must surface the dropped override (requested vs effective):\n{out}"
        );
        assert!(
            out.contains("ENFORCED (pinned by db-org"),
            "explain-security must report the pin outcome:\n{out}"
        );
    }

    /// CFG6: a conformance scenario mixing file and database layers resolves
    /// pins, conflicts, and org authority as specified. Exercises the
    /// resolver + both explain renderers over injected DB layers.
    #[test]
    #[serial_test::serial(env)]
    fn e2e_config_conformance_file_and_db_layers() {
        let temp = tempfile::tempdir().unwrap();
        // In-tree repo file: relaxes a security key AND sets a task-runner that
        // the database repo layer will disagree with.
        let repo_path = temp.path().join("repo.toml");
        std::fs::write(
            &repo_path,
            "[sandbox]\nallow-network = true\n[repo]\ntask-runner = \"make\"\n",
        )
        .unwrap();
        let paths = Paths {
            system: temp.path().join("system.toml"),
            user: temp.path().join("user.toml"),
            repo: Some(repo_path),
            repo_user: None,
            cli_config: None,
        };

        let injected = vec![
            // Org authority pins the security key from a foundational scope.
            InjectedLayer::with_fragment_and_pins(
                Scope::DbOrg,
                serde_json::json!({ "sandbox": { "allow-network": false } }),
                "org",
                ["sandbox.allow-network".to_string()],
            ),
            // Database repo layer shadows the in-tree repo task-runner.
            InjectedLayer::with_fragment(
                Scope::DbRepo,
                serde_json::json!({ "repo": { "task-runner": "just" } }),
                "repo-overrides",
            ),
        ];
        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // 1. Org authority + pin: the pinned org value wins and the repo
        //    relaxation is dropped.
        assert_eq!(
            resolved.json.pointer("/sandbox/allow-network"),
            Some(&serde_json::Value::Bool(false)),
            "org authority (pinned) must win"
        );
        assert!(
            resolved.provenance.enforced.contains("sandbox.allow-network"),
            "the org pin must mark the key enforced"
        );

        // 2. Database-repo vs in-tree-repo conflict is recorded for task-runner.
        assert_eq!(
            resolved.json.pointer("/repo/task-runner").and_then(|v| v.as_str()),
            Some("just")
        );
        let conflict = resolved
            .conflicts
            .iter()
            .find(|c| c.key == "repo.task-runner")
            .expect("a db-repo vs in-tree conflict must be recorded");
        assert_eq!(conflict.db_value, "just");
        assert_eq!(conflict.in_tree_value, "make");
        assert_eq!(conflict.winning_scope, Scope::DbRepo);
        assert_eq!(conflict.shadowed_scope, Scope::Repo);

        // 3. `--explain` for the contested key surfaces the conflict warning
        //    and names the winning DB layer.
        let explain = render_explain("repo.task-runner", &resolved);
        assert!(
            explain.contains("Winning scope: db-repo")
                && explain
                    .contains("WARNING: database-repo override shadows the in-tree repo value")
                && explain.contains("from fragment: repo-overrides"),
            "explain must surface the db-repo conflict warning:\n{explain}"
        );

        // 4. `--explain-security` surfaces the pinned org authority and the
        //    dropped repo relaxation.
        let consent: std::collections::HashMap<&'static str, HookConsent> = Default::default();
        let sec = render_explain_security(
            &resolved.json,
            &resolved.provenance,
            &resolved.conflicts,
            &consent,
            // These two fixtures are about the PIN mechanism, not the
            // third-party floor, so they fix the session policy explicitly
            // rather than letting an inherited `AH_THIRD_PARTY_GRANT` decide.
            SessionPolicy::UNRESTRICTED,
            &resolved.layer_errors,
            None,
        );
        assert!(
            sec.contains("effective value: false")
                && sec.contains("ENFORCED (pinned by db-org")
                && sec.contains("requested override dropped by pin: repo requested true"),
            "explain-security must show the org pin dropping the repo relaxation:\n{sec}"
        );
    }
    /// `ah config set` and `ah config delete` write through a dotfiles-managed
    /// symlink: the target is updated and the link survives both.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn config_set_and_delete_write_through_a_symlinked_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("dotfiles-config.toml");
        std::fs::write(&source, "[repo]\nname = \"keep-me\"\n").expect("seed source");
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&source, &link).expect("symlink");
        let is_link = || std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink();

        write_config_value(&link, "repo.task-runner", "just").expect("set through link");
        assert!(is_link(), "`ah config set` replaced the symlink");
        assert!(std::fs::read_to_string(&source).unwrap().contains("task-runner = \"just\""));

        remove_config_value(&link, "repo.task-runner").expect("delete through link");
        assert!(is_link(), "`ah config delete` replaced the symlink");
        let content = std::fs::read_to_string(&source).unwrap();
        assert!(!content.contains("task-runner") && content.contains("keep-me"));
    }

    /// `write_config_key` preserves the value's TOML type, leaves every other
    /// key alone, and does not widen the file's permissions.
    ///
    /// The typing half is the bug `ah server remote-tasks` hit: the string-only
    /// writer produced `accept-remote-tasks = "false"`, which every
    /// pointer-reading consumer treats as "not a boolean" and answers with its
    /// default — a setting that reports success and changes nothing.
    ///
    /// The permissions half is a property of the atomic write: replacing a file
    /// by rename replaces its metadata too, so an operator who tightened
    /// `config.toml` to `0600` would otherwise have it widened back to the umask
    /// default by the next `ah config set`.
    #[test]
    #[serial_test::parallel(env)]
    fn write_config_key_is_typed_and_preserves_the_file_it_replaces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[repo]\nname = \"keep-me\"\n").expect("seed config");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("tighten the seeded config");
        }

        write_config_key(
            &path,
            "daemon.accept-remote-tasks",
            toml::Value::Boolean(false),
        )
        .expect("write a boolean key");

        let document = std::fs::read_to_string(&path)
            .expect("read back")
            .parse::<toml::Value>()
            .expect("parse back");
        assert_eq!(
            document.get("daemon").and_then(|daemon| daemon.get("accept-remote-tasks")),
            Some(&toml::Value::Boolean(false)),
            "the key must read back as a boolean, not as the string \"false\"; \n{document}"
        );
        assert_eq!(
            document.get("repo").and_then(|repo| repo.get("name")),
            Some(&toml::Value::String("keep-me".to_owned())),
            "every other key must survive; \n{document}"
        );

        // The string-typed entry point still writes strings, so the callers it
        // has always backed are unchanged.
        write_config_value(&path, "repo.task-runner", "just").expect("write a string key");
        let document = std::fs::read_to_string(&path)
            .expect("read back")
            .parse::<toml::Value>()
            .expect("parse back");
        assert_eq!(
            document.get("repo").and_then(|repo| repo.get("task-runner")),
            Some(&toml::Value::String("just".to_owned())),
            "the string-only path must keep writing strings; \n{document}"
        );
        assert_eq!(
            document.get("daemon").and_then(|daemon| daemon.get("accept-remote-tasks")),
            Some(&toml::Value::Boolean(false)),
            "and must not retype the boolean written before it; \n{document}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "the atomic replacement must carry the original file's mode, got {mode:o}"
            );
        }

        // No temp file is left behind on the success path.
        let leftovers: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|entry| entry.extension().is_some_and(|ext| ext == "tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "the atomic write must not leave a temp file: {leftovers:?}"
        );
    }

    /// Self-Hosted-Fleet M8: `ah config --explain` prints the resolved user
    /// file with the reason, the per-platform file a switch left behind, and a
    /// `user-config-location` set in a non-system layer as ignored — while the
    /// system and environment layers (where it is honored) are not flagged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_explain_reports_user_config_location() {
        use config_core::Scope;
        use config_core::paths::UserConfigLocationReason;
        let mut provenance = config_core::provenance::Provenance::default();
        provenance.changes.insert(
            "user-config-location".into(),
            vec![
                (Scope::System, serde_json::json!("xdg")),
                (Scope::Env, serde_json::json!("xdg")),
                (Scope::User, serde_json::json!("/elsewhere.toml")),
                (Scope::Repo, serde_json::json!("platform")),
            ],
        );
        let user = std::path::Path::new("/xdg/agent-harbor/config.toml");
        let left = std::path::Path::new("/platform/agent-harbor/config.toml");
        let out = render_user_config_location(
            user,
            &UserConfigLocationReason::SystemKey("xdg".into()),
            Some(left),
            &provenance,
        );
        assert!(
            out.contains(
                "User configuration file: /xdg/agent-harbor/config.toml \
                 (user-config-location = \"xdg\" in the system file)"
            ),
            "{out}"
        );
        assert!(
            out.contains("/platform/agent-harbor/config.toml still holds settings"),
            "{out}"
        );
        assert!(out.contains("in the user layer"), "{out}");
        assert!(out.contains("in the repo layer"), "{out}");
        assert!(out.contains("is only honored at system scope"), "{out}");
        assert!(!out.contains("in the system layer"), "{out}");
        assert!(!out.contains("in the environment layer"), "{out}");
        assert_eq!(out.matches("ignored:").count(), 2, "{out}");

        // The default case says so and reports nothing else.
        let plain = render_user_config_location(
            user,
            &UserConfigLocationReason::PlatformDefault,
            None,
            &config_core::provenance::Provenance::default(),
        );
        assert!(plain.contains("(default platform path)"), "{plain}");
        assert!(
            !plain.contains("note:") && !plain.contains("ignored:"),
            "{plain}"
        );
    }
}
