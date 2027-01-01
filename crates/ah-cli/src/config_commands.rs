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
#[cfg(test)]
use config_core::load_all;
use config_core::paths;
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
    /// Run the subcommand. `repo` is the global `--repo`; without it the
    /// repository is discovered from the working directory, the same way for
    /// every subcommand ([`config_repo_root`]).
    pub async fn run(self, repo: Option<&str>, global_config: Option<&str>) -> Result<()> {
        match self {
            ConfigCommands::Show { key, show_origin } => {
                show_config(key.as_deref(), show_origin, repo, global_config).await
            }
            ConfigCommands::Get { key } => get_config_value(&key, repo, global_config).await,
            ConfigCommands::Set { key, value, scope } => {
                set_config_value(&key, &value, &scope, repo, global_config).await
            }
            ConfigCommands::Explain { key } => {
                explain(Some(&key), repo.map(str::to_owned), global_config).await
            }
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

#[allow(clippy::too_many_arguments)]
pub async fn run_positional(
    subcommand: Option<ConfigCommands>,
    key: Option<String>,
    value: Option<String>,
    delete: bool,
    show_origin: bool,
    user: bool,
    repo: Option<&str>,
    global_config: Option<&str>,
) -> Result<()> {
    if let Some(subcommand) = subcommand {
        return subcommand.run(repo, global_config).await;
    }

    match (key, value, delete) {
        (None, None, false) => show_config(None, show_origin, repo, global_config).await,
        (Some(key), None, false) => show_config(Some(&key), show_origin, repo, global_config).await,
        (Some(key), Some(value), false) => {
            let scope = positional_write_scope(user);
            set_config_value(&key, &value, scope, repo, global_config).await
        }
        (Some(key), None, true) => {
            delete_config_value(&key, positional_write_scope(user), repo, global_config).await
        }
        (None, Some(_), false) => anyhow::bail!("configuration value requires a key"),
        (None, _, true) => anyhow::bail!("--delete requires a configuration key"),
        (_, Some(_), true) => anyhow::bail!("--delete cannot be combined with a value"),
    }
}

fn positional_write_scope(_user: bool) -> &'static str {
    "user"
}

/// The repository every `ah config` subcommand reads and writes: `--repo` when
/// given, otherwise the nearest version-control root above the working
/// directory ([`config_core::paths::discover_repo_root`]) — the rule `ah task`,
/// `ah agent start` and its policy-floor gate resolve repository configuration
/// by (`specs/Configuration.md` §"Repository discovery").
///
/// One function for `show`, `get`, `explain`, `--explain-security`, `set` and
/// `--delete`: when `set` discovered the repository and `get`/`explain` did
/// not, `ah config set ui_broker.mode full --scope repo` succeeded and `get`
/// then said the key was not found, and a repository pin refused a
/// `repo-user` write that `explain` could not show.
pub(crate) fn config_repo_root(repo: Option<&str>) -> Option<PathBuf> {
    match repo {
        Some(path) => Some(PathBuf::from(path)),
        None => paths::discover_repo_root_from_cwd(),
    }
}

/// The resolution every `ah config` subcommand reports from and checks writes
/// against: exactly what a command run here loads — the repository of
/// [`config_repo_root`], the workspace's configuration source, and `--config`.
fn resolve_here(
    repo: Option<&str>,
    config_file: Option<&str>,
) -> Result<(Option<PathBuf>, crate::config::ConfigResult)> {
    let root = config_repo_root(repo);
    let root_text = root.as_ref().map(|root| root.to_string_lossy().into_owned());
    let resolved = crate::config::load_config(root_text.as_deref(), config_file, None)?;
    Ok((root, resolved))
}

async fn show_config(
    key_filter: Option<&str>,
    show_origin: bool,
    repo: Option<&str>,
    config_file: Option<&str>,
) -> Result<()> {
    let (_, result) = resolve_here(repo, config_file)?;
    warn_about_undeclared_status_bar_widgets(&result);
    warn_about_retired_extras_keys(&result.paths);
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

/// Warn, on standard error, of every contributed status row widget the user
/// configuration names that no enabled Extension declares
/// (`specs/Session-Viewer-Status-Bar.md` § Configuration; operator decision
/// of 2026-11-23). It is a warning, not a fault: the configuration loads as
/// it is, because a shared configuration may name an Extension that is not
/// installed here, and the session viewer still rejects such a template when
/// it starts. The `[tui.status-bar]` keys are read from the user file alone,
/// so that is the file checked and named; the declared widgets come from the
/// enabled Extensions' installed plugin manifests
/// ([`ah_extensions::status_bar_widgets`]).
fn warn_about_undeclared_status_bar_widgets(result: &crate::config::ConfigResult) {
    let user = &result.paths.user;
    let Ok(layer) = config_core::loader::read_layer(user, config_core::Scope::User) else {
        // Absent, unreadable or rejected: the loader reports the last two.
        return;
    };
    if layer.json.pointer("/tui/status-bar").is_none() {
        return;
    }
    // Without a configuration directory nothing is installed.
    let roots = if ah_core::ah_base_config_dir().is_some() {
        ah_extensions::store::extensions_store_roots()
    } else {
        Vec::new()
    };
    let store = crate::extensions_resolve::resolution_store_over(result, roots);
    let declared = ah_extensions::status_bar_widgets::contributed_status_bar_widgets(
        &store,
        &result.resolved_json,
    );
    for undeclared in
        ah_extensions::status_bar_widgets::undeclared_status_bar_widgets(&layer.json, &declared)
    {
        eprintln!("{}", undeclared.warning(user));
    }
}

/// Warn, on standard error, of every entry (`[[review_agents]]`,
/// `[roles.<role>]`, `[execution-profiles.<name>]`) in a configuration file
/// that still names its Extension set with the retired `extras` key. It is a warning, not a fault: the loader
/// reads the key as `extensions`
/// (`ah_config_types::extensions::rename_retired_extras_keys`), so the
/// entries keep their Extensions; the warning names the file and the key and
/// says what to rename it to. An entry that sets both keys is a fault the
/// loader reports instead.
fn warn_about_retired_extras_keys(paths: &config_core::paths::Paths) {
    for message in retired_extras_key_warnings(paths) {
        eprintln!("{message}");
    }
}

/// The warnings [`warn_about_retired_extras_keys`] prints, one per retired key,
/// in file order (system, user, repository, repository-user, `--config`).
fn retired_extras_key_warnings(paths: &config_core::paths::Paths) -> Vec<String> {
    let files = [Some(&paths.system), Some(&paths.user)]
        .into_iter()
        .chain([
            paths.repo.as_ref(),
            paths.repo_user.as_ref(),
            paths.cli_config.as_ref(),
        ])
        .flatten();
    let mut warnings = Vec::new();
    for file in files {
        // Absent, unreadable or not TOML: the loader reports the last two.
        let Ok(content) = std::fs::read_to_string(file) else {
            continue;
        };
        let Ok(json) = toml::from_str::<serde_json::Value>(&content) else {
            continue;
        };
        for retired in ah_config_types::extensions::retired_extras_keys(&json)
            .into_iter()
            .filter(|retired| !retired.conflicts)
        {
            warnings.push(format!(
                "warning: {}: {} is the retired name of this Extension set; it is read as \
                 {}, so rename it to that",
                file.display(),
                retired.key,
                retired.replacement
            ));
        }
    }
    warnings
}

/// The two parts of a resolution `ah config show` and `ah config get` read.
struct ResolvedView<'a> {
    json: &'a serde_json::Value,
    provenance: &'a config_core::provenance::Provenance,
}

/// The value the policy floor leaves for `key` when it is a security-critical
/// key some scope sets, as `ah config --explain` prints it; `None` for any other
/// key, and for a security-critical key no scope sets or the floor refuses.
fn floored_value(key: &str, provenance: &config_core::provenance::Provenance) -> Option<String> {
    let security_key = ah_config_types::policy_floor::SecurityCriticalKey::from_dotted(key)?;
    if security_key.dotted().contains('*') {
        return None;
    }
    let report = crate::security_floor::evaluate(
        provenance,
        ah_config_types::policy_floor::SessionPolicy::from_env(),
    );
    crate::security_floor::explain_rows(&report)
        .into_iter()
        .find(|row| row.key == security_key.dotted())
        .and_then(|row| row.effective)
}

async fn get_config_value(key: &str, repo: Option<&str>, config_file: Option<&str>) -> Result<()> {
    match config_get_value(key, repo, config_file)? {
        Some(value) => println!("{value}"),
        None => {
            println!("Configuration key '{}' not found", key);
            std::process::exit(1);
        }
    }
    Ok(())
}

/// The value `ah config get <key>` prints, resolved here (or at `repo`), or
/// `None` when no layer sets it.
fn config_get_value(
    key: &str,
    repo: Option<&str>,
    config_file: Option<&str>,
) -> Result<Option<String>> {
    let (_, resolved) = resolve_here(repo, config_file)?;
    Ok(resolved_value(&resolved, key))
}

/// `key`'s value in `resolved`, as `ah config get` prints it.
fn resolved_value(resolved: &crate::config::ConfigResult, key: &str) -> Option<String> {
    // A security-critical key's value is the one the monotonic policy floor
    // leaves, not the layered merge (`specs/Configuration.md` § Monotonic
    // evaluation: "The constrained value reaches the consumers"): a repository
    // may not relax it below a stricter scope above it. The desktop app reads
    // `intents.from-links.session-popup` through this command. A key no scope
    // sets keeps the answer below (not found, or its merged default).
    floored_value(key, &resolved.provenance)
        .or_else(|| get_nested_value(&resolved.resolved_json, key))
}

async fn set_config_value(
    key: &str,
    value: &str,
    scope: &str,
    repo: Option<&str>,
    config_file: Option<&str>,
) -> Result<()> {
    // The files written and the pins checked are those of the resolution
    // `get` and `explain` report from, so a write lands where they read and a
    // refusal names a pin `explain` shows.
    let (_, resolved) = resolve_here(repo, config_file)?;
    let (target, written) =
        set_config_value_with(&resolved.paths, &resolved.provenance, key, value, scope)?;
    let shown = match &written {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    println!("Set {key}={shown} in {scope} scope ({})", target.display());
    Ok(())
}

/// `ah config set` over explicit `paths`, with the pins of their file layers.
#[cfg(test)]
fn set_config_value_at(
    paths: &paths::Paths,
    key: &str,
    value: &str,
    scope: &str,
) -> Result<(PathBuf, serde_json::Value)> {
    let resolved = load_all(paths, None)?;
    set_config_value_with(paths, &resolved.provenance, key, value, scope)
}

/// `ah config set` over `paths`, checked against the pins in `provenance`:
/// refuse a write a pin would discard or a trusted-only table refuses from
/// `scope`, interpret `value` by the key's schema type, and write it. Returns
/// the file written and the value.
fn set_config_value_with(
    paths: &paths::Paths,
    provenance: &config_core::provenance::Provenance,
    key: &str,
    value: &str,
    scope: &str,
) -> Result<(PathBuf, serde_json::Value)> {
    let target_scope = write_scope(scope)?;
    let target = config_write_path(scope, paths)?;
    refuse_scope_write(key, target_scope)?;
    refuse_pinned_write(provenance, key, target_scope, "set")?;
    refuse_trusted_only_write(key, target_scope)?;

    let parsed_value = parse_config_value(key, value, target_scope)?;
    let toml_value = toml::Value::try_from(&parsed_value)
        .map_err(|err| anyhow::anyhow!("cannot write '{key}' as TOML: {err}"))?;
    // Every scope commits through the compare-and-swap path (Self-Hosted-Fleet
    // M9, `specs/Configuration.md` "Writing configuration files"): a concurrent
    // editor's change is never lost and the file's comments survive. The user
    // scope lands on the path `discover_paths` resolved from
    // `user-config-location` / `AH_USER_CONFIG_LOCATION` / `AH_HOME` (M8).
    // The pin and trusted-only refusals above run first, once. The patch the
    // commit re-applies after a conflict sets only `key` to the value already
    // checked, and a concurrent change to the target file cannot add a pin
    // that binds the target scope (a pin binds only the scopes above the
    // layer that declares it), so no retry writes anything the refusals did
    // not allow.
    write_config_key(&target, key, toml_value)?;
    Ok((target, parsed_value))
}

/// The [`config_core::Scope`] a write `scope` name targets.
fn write_scope(scope: &str) -> Result<config_core::Scope> {
    match scope {
        "user" => Ok(config_core::Scope::User),
        "repo" => Ok(config_core::Scope::Repo),
        "repo-user" => Ok(config_core::Scope::RepoUser),
        "cli-config" => Ok(config_core::Scope::CliConfig),
        other => anyhow::bail!(
            "unsupported config scope '{}'; expected user, repo, repo-user, or cli-config",
            other
        ),
    }
}

/// Refuse a write of `key` into `target` that a pin bound below `target`
/// would mask out of the merge — a pin on the key, on a table containing it,
/// or on a key inside it. Reporting success for a value the merge discards is
/// the failure this exists to prevent (`specs/Configuration.md`
/// §"Admin-enforced values": enforced values are read-only to the scopes above
/// the pin, and the CLI "prevents writes with a clear error"). The refusal is
/// config-core's [`config_core::provenance::PinnedWrite`], the one every
/// configuration writer reports.
pub(crate) fn refuse_pinned_write(
    provenance: &config_core::provenance::Provenance,
    key: &str,
    target: config_core::Scope,
    verb: &'static str,
) -> Result<()> {
    provenance.refuse_pinned_write(verb, key, target)?;
    Ok(())
}

/// Refuse writing a key into a scope its declaration does not
/// admit (`ah_config_types::key_scopes`; `specs/Configuration.md` §
/// "Enforcement at load", "Writes"): the loader would remove the value, so
/// reporting success would be reporting a value nothing reads. A write of a
/// table containing such a key is refused too. Deleting one stays allowed:
/// it is the repair.
pub(crate) fn refuse_scope_write(key: &str, target: config_core::Scope) -> Result<()> {
    use ah_config_types::key_scopes::{entry_for, refused_entries_within};
    let key = config_core::provenance::loaded_key(key);
    let class = target.layer_class();
    let entry = entry_for(key);
    let refused = if entry.admits(class) {
        refused_entries_within(key, class).next()
    } else {
        Some(entry)
    };
    if let Some(entry) = refused.filter(|entry| entry.not_from_workspace_or_repository) {
        anyhow::bail!(
            "Cannot set '{key}' in {} scope: {} is not read from a workspace or repository \
             layer, so this scope's value would be ignored; use --scope user",
            format_scope(target),
            entry.prefix,
        );
    }
    if let Some(entry) = refused {
        anyhow::bail!(
            "Cannot set '{key}' in {} scope: {} is {} scope, read by the daemon from the \
             system, managed and user files only, so this scope's value would be refused; \
             use --scope user",
            format_scope(target),
            entry.prefix,
            entry.scope
        );
    }
    Ok(())
}

/// Refuse setting a key of a **trusted-only** table from an untrusted scope.
///
/// `[plugin-host]` is settable only from trusted scopes, and
/// `ah_plugin_host::config::effective_policy` refuses a repository layer that
/// sets any of it, halting every plugin owner. Writing one there would report
/// success and break plugins, so the write is refused up front. Deleting such
/// a key from a repository file is the repair and stays allowed.
fn refuse_trusted_only_write(key: &str, target: config_core::Scope) -> Result<()> {
    use ah_config_types::plugin_host::TABLE;
    use ah_config_types::policy_floor::ConfigScopeTier;
    use config_core::provenance::path_covers;

    let trusted_only = path_covers(TABLE, key) || path_covers(key, TABLE);
    if trusted_only && target.trust_tier() == ConfigScopeTier::Untrusted {
        anyhow::bail!(
            "Cannot set '{key}' in {} scope: [{TABLE}] is trusted configuration, settable only \
             from trusted scopes (system, user, database, environment, --config, flags); a \
             repository's .agents/config.toml or .agents/config.user.toml may not set it",
            format_scope(target)
        );
    }
    Ok(())
}

/// The value `ah config set <key> <value>` writes into `target`, interpreted
/// by the key's schema type (`config_core::cli_value`).
///
/// A refused value is reported by key, scope and what the key accepts — never
/// by the value, which may be a secret.
fn parse_config_value(
    key: &str,
    value: &str,
    target: config_core::Scope,
) -> Result<serde_json::Value> {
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
    config_core::cli_value::typed_cli_value(key, value).map_err(|error| {
        anyhow::anyhow!(
            "Cannot set '{key}' in {} scope: it takes {}; the value given is not one",
            format_scope(target),
            error.accepts()
        )
    })
}

fn config_write_path(scope: &str, paths: &config_core::paths::Paths) -> Result<PathBuf> {
    match scope {
        "user" => Ok(paths.user.clone()),
        "repo" => paths.repo.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "repo scope is unavailable outside a repository (no version-control root was \
                 found from the working directory; pass --repo <path>)"
            )
        }),
        "repo-user" => paths.repo_user.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "repo-user scope is unavailable outside a repository (no version-control root \
                 was found from the working directory; pass --repo <path>)"
            )
        }),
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

pub use config_core::writer::write_config_key;

async fn delete_config_value(
    key: &str,
    scope: &str,
    repo: Option<&str>,
    config_file: Option<&str>,
) -> Result<()> {
    let (_, resolved) = resolve_here(repo, config_file)?;
    let target = delete_config_value_with(&resolved.paths, &resolved.provenance, key, scope)?;
    println!(
        "Deleted {} from {} scope ({})",
        key,
        scope,
        target.display()
    );
    Ok(())
}

/// `ah config <key> --delete` over explicit `paths`, with the pins of their
/// file layers.
#[cfg(test)]
fn delete_config_value_at(paths: &paths::Paths, key: &str, scope: &str) -> Result<PathBuf> {
    let resolved = load_all(paths, None)?;
    delete_config_value_with(paths, &resolved.provenance, key, scope)
}

/// `ah config <key> --delete` over `paths`, checked against the pins in
/// `provenance`. Returns the file edited.
fn delete_config_value_with(
    paths: &paths::Paths,
    provenance: &config_core::provenance::Provenance,
    key: &str,
    scope: &str,
) -> Result<PathBuf> {
    let target_scope = write_scope(scope)?;
    let target = config_write_path(scope, paths)?;
    refuse_pinned_write(provenance, key, target_scope, "delete")?;
    remove_config_value(&target, key)?;
    Ok(target)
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
    let (_, resolved) = resolve_here(repo.as_deref(), config_file)?;
    if key == Some("spend") {
        print!("{}", render_spend_explain(&resolved.paths));
        return Ok(());
    }
    let mut out = String::new();
    if let Some(key) = key {
        let generic =
            render_key_explain(key, &resolved.provenance, &resolved.conflicts, &|scope| {
                layer_origin(&resolved, scope)
            });
        // `[agent-config]` (SAC-M1) merges whole items, accumulates lists and
        // gates repository values on consent, so the per-leaf history above
        // cannot say which layer's command or rule is in effect; the
        // section's own resolution can.
        let agent_config = if key == "agent-config" || key.starts_with("agent-config.") {
            let db = ah_local_db::Database::open_daemon_default().await.ok();
            crate::agent_config_consent::resolve_with_store(
                resolved.effective.layers(),
                SessionPolicy::from_env(),
                db.as_ref(),
                &crate::agent_config_consent::ConsentTerms::of(&resolved)?,
            )
            .await
            .explain(key)
        } else {
            None
        };
        match agent_config {
            Some(text) => {
                out.push_str(&text);
                if !generic.starts_with("Configuration key '") {
                    out.push('\n');
                    out.push_str(&generic);
                }
            }
            None => out.push_str(&generic),
        }
        out.push('\n');
    }
    out.push_str(&render_configuration_sources(&resolved));
    print!("{out}");
    Ok(())
}

/// `ah config --explain spend`: the effective hierarchical spend policy, the
/// layer that set each ceiling, and the pin that bounds it.
///
/// Built on the file layers only (system, user, repo, `--config`). The
/// database-backed org and team layers, and the repo-user layer, are not read
/// here yet; the output names them so an absent pin is never mistaken for an
/// absent org policy.
fn render_spend_explain(paths: &config_core::paths::Paths) -> String {
    use std::fmt::Write as _;
    let (layers, notes) = ah_rest_server::budget::spend_file_layers(paths);
    let effective = ah_org_context::spend_policy::resolve_spend_policy(&layers);

    let mut out = String::new();
    let _ = writeln!(out, "Spend policy (effective):");
    if effective.numeric.is_empty() {
        let _ = writeln!(out, "  (no ceilings set)");
    }
    for (key, resolved) in &effective.numeric {
        let value = if key.ends_with("_usd") {
            format!("${}", format_microdollars(resolved.value))
        } else {
            resolved.value.to_string()
        };
        let pinned = match resolved.pinned_by {
            Some(pin) => format!("pinned by {}", pin.label()),
            None => "not pinned".to_string(),
        };
        let _ = writeln!(
            out,
            "  {key:<34} {value:>18}   set by {:<16} {pinned}",
            resolved.set_by.label()
        );
    }
    if let Some(mode) = &effective.subscription_accounting {
        let _ = writeln!(
            out,
            "  {:<34} {:?} (set by {})",
            "subscription_accounting",
            mode.value,
            mode.set_by.label()
        );
    }
    if let Some(policy) = &effective.unpriced_model_policy {
        let _ = writeln!(
            out,
            "  {:<34} {:?} (set by {})",
            "unpriced_model_policy",
            policy.value,
            policy.set_by.label()
        );
    }
    if !effective.diagnostics.is_empty() {
        let _ = writeln!(out, "Refused by a pin:");
        for d in &effective.diagnostics {
            let _ = writeln!(
                out,
                "  {}: {} asked for {} but {} pins {}",
                d.field,
                d.layer.label(),
                d.requested,
                d.pinned_by.label(),
                d.kept
            );
        }
    }
    let _ = writeln!(out, "Layers:");
    for note in notes {
        let _ = writeln!(out, "  {note}");
    }
    out
}

/// Render microdollars as a decimal USD amount with six fractional digits.
fn format_microdollars(microdollars: u64) -> String {
    format!(
        "{}.{:06}",
        microdollars / 1_000_000,
        microdollars % 1_000_000
    )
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
        Scope::Managed => {
            config_core::paths::managed_config_path(&resolved.paths.system).map(|p| path(&p))
        }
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
    let listed: Vec<&str> =
        resolved.builtin_defaults.iter().map(|(_, origin)| origin.as_str()).collect();
    (!listed.is_empty()).then(|| format!("built-in Extension defaults: {}", listed.join(", ")))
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
            let status = match error.kind {
                config_core::LayerLoadErrorKind::ValueIgnored => "LOADED IN PART",
                config_core::LayerLoadErrorKind::Unreadable
                | config_core::LayerLoadErrorKind::Invalid => "NOT LOADED",
            };
            format!("{status}: {error}")
        } else {
            match (*scope, layer_origin(resolved, *scope)) {
                (Scope::WorkspaceFile, Some(origin)) => format!(
                    "{origin} (loaded; trust: {})",
                    resolved.provenance.trust_tier(Scope::WorkspaceFile)
                ),
                (Scope::WorkspaceFile, None) => "(no workspace file loaded)".to_string(),
                (Scope::BuiltIn, Some(origin)) => format!("{origin} (loaded)"),
                (Scope::BuiltIn, None) => {
                    "(no built-in Extension declares a default enablement and no model \
                     tiers ship)"
                        .to_string()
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
        // CKS-M1: how many values the loader refused from this layer by
        // their keys' scope (`specs/Configuration.md` § "Reporting").
        let refused = resolved.provenance.scope_refusal_count(*scope);
        let status = if refused == 0 {
            status
        } else {
            format!("{status}; {refused} refused by key scope")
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
    // A workspace, database or repository layer's value never reaches the
    // merge (the key is `host` scope, CKS-M1); it is listed from the loader's
    // scope refusals.
    let ignored = provenance
        .changes
        .get(USER_CONFIG_LOCATION_KEY)
        .into_iter()
        .flatten()
        .filter(|(scope, _)| !matches!(scope, config_core::Scope::System | config_core::Scope::Env))
        .map(|(scope, value)| (*scope, value))
        .chain(
            provenance
                .scope_refusals_for(USER_CONFIG_LOCATION_KEY)
                .map(|refusal| (refusal.scope, &refusal.value)),
        );
    for (scope, value) in ignored {
        let _ = writeln!(
            out,
            "  ignored: {USER_CONFIG_LOCATION_KEY} = {value} in the {} layer: \
             `{USER_CONFIG_LOCATION_KEY}` is only honored at system scope",
            format_scope(scope)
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

    let winner = prov.winner.get(key).copied();
    let pin = prov.pin_covering(key);
    let mut refused_pins = prov.refused_pins_for(key).peekable();
    // A key no layer set can still be worth explaining: a pin at its default
    // holds it unset, and the values that pin dropped (or a pin that was
    // refused) are exactly what the reader is looking for. So is a key whose
    // layers' values the policy floor did not take.
    let mut scope_refusals = prov.scope_refusals_for(key).peekable();
    let is_set = prov.changes.contains_key(key);
    if winner.is_none()
        && !is_set
        && pin.is_none()
        && refused_pins.peek().is_none()
        && scope_refusals.peek().is_none()
        && !prov.dropped.contains_key(key)
    {
        let _ = writeln!(out, "Configuration key '{key}' not found");
        return out;
    }

    let _ = writeln!(out, "Configuration key: {key}");
    // CKS-M1: the key's declared scope and every value the loader refused
    // because of it (`specs/Configuration.md` § "Reporting").
    let _ = writeln!(out, "key scope: {}", key_scope_description(key));
    for refusal in scope_refusals {
        let _ = writeln!(out, "{}", refused_line(refusal));
    }
    match winner {
        Some(scope) => {
            let _ = writeln!(out, "Winning scope: {}", format_scope(scope));
            if let Some(origin) = origin(scope) {
                let _ = writeln!(out, "Winning layer: {origin}");
            }
        }
        None if is_set => {
            let _ = writeln!(
                out,
                "Winning scope: (none — the policy floor decides the key)"
            );
        }
        None => {
            let _ = writeln!(out, "Winning scope: (none — the key is unset)");
        }
    }

    // Database layer + owning fragment for a database-sourced winning value.
    if let Some(scope) = winner.filter(|scope| scope.is_database()) {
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

    // Explicit pin state (naming the scope whose pin bound the key, and the
    // table it pinned when the pin is on a table containing the key), plus the
    // legacy ENFORCED status line for backward compatibility.
    match pin {
        Some((pinned, pin_scope)) if pinned == key => {
            let _ = writeln!(
                out,
                "Pin state: PINNED by {} (cannot be overridden by higher scopes)",
                format_scope(pin_scope)
            );
            let _ = writeln!(out, "Status: ENFORCED (cannot be overridden)");
        }
        Some((pinned, pin_scope)) => {
            let _ = writeln!(
                out,
                "Pin state: PINNED by {} through its pin on `{pinned}` (cannot be overridden by higher scopes)",
                format_scope(pin_scope)
            );
            let _ = writeln!(out, "Status: ENFORCED (cannot be overridden)");
        }
        None => {
            let _ = writeln!(out, "Pin state: not pinned");
        }
    }
    for refused in refused_pins {
        let _ = writeln!(
            out,
            "Pin refused: {}'s pin on `{}` was not applied: {}",
            format_scope(refused.scope),
            refused.key,
            refused.reason.describe()
        );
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

/// `key`'s declared scope with the layers it admits, as `key scope:` prints
/// it (`ah_config_types::key_scopes`).
fn key_scope_description(key: &str) -> String {
    ah_config_types::key_scopes::entry_for(key).describe()
}

/// One `refused:` line: the layer, with its tier, the value it requested
/// (printed as the report prints any requested value) and why it was
/// refused (`specs/Configuration.md` § "Reporting").
fn refused_line(refusal: &config_core::provenance::ScopeRefusal) -> String {
    format!(
        "refused: {} requested {} — {}",
        refusal.layer_label(),
        ah_config_types::branch::visible(&refusal.value.to_string()),
        refusal.reason()
    )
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
    // The repository is the one every `ah config` subcommand resolves
    // ([`config_repo_root`]): the nearest version-control root.
    let (root, resolved) = resolve_here(repo.as_deref(), config_file)?;
    let discovered = root.map(|root| root.to_string_lossy().into_owned());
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
        let hook = get_nested_json(json, key).and_then(|value| {
            serde_json::from_value::<ah_config_types::branch::CommandHook>(value.clone()).ok()
        });
        let set_by = crate::rest_branch_cmd::hook_scope(prov, key);
        let state = match &hook {
            None => HookConsent::Unknown,
            Some(_) if !is_untrusted_layer(prov, set_by) => HookConsent::Trusted,
            Some(hook) => match db.as_ref() {
                None => HookConsent::Unknown,
                Some(db) => {
                    let folders = crate::rest_branch_cmd::ConsentFolders::of(&resolved);
                    let consent_scope = folders.consent_scope(set_by);
                    let shell =
                        crate::rest_branch_cmd::hook_shell_for(&resolved, prov.trust_tier(set_by))?;
                    let text = crate::rest_branch_cmd::hook_text(hook, &shell);
                    match branch_hook_consented(db, key, &text, consent_scope.as_deref()).await {
                        Ok(true) => HookConsent::Granted,
                        Ok(false) => HookConsent::NotGranted,
                        Err(_) => HookConsent::Unknown,
                    }
                }
            },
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
    // `[agent-config]` (SAC-M1): its security-critical values merge and are
    // consent-gated by the section's own resolver, from the store the
    // `[branch]` hooks above use, so its block reports that resolution.
    let terms = crate::agent_config_consent::ConsentTerms::of(&resolved)?;
    let agent_config = crate::agent_config_consent::resolve_with_store(
        resolved.effective.layers(),
        session,
        db.as_ref(),
        &terms,
    )
    .await;
    print!(
        "{}",
        crate::agent_config_consent::render_explain_security(&agent_config, db.is_some(), &terms)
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
    use ah_config_types::branch::visible;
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
            let status = match error.kind {
                config_core::LayerLoadErrorKind::ValueIgnored => "LAYER LOADED IN PART",
                config_core::LayerLoadErrorKind::Unreadable
                | config_core::LayerLoadErrorKind::Invalid => "LAYER NOT LOADED",
            };
            let _ = writeln!(out, "{status}: {}", visible(&error.to_string()));
        }
    }
    let _ = writeln!(out);

    // The keys are `SecurityCriticalKey::ALL` (TPWI M17: one declaration, emitted
    // by the same macro invocation as the variants, their spellings, lattices and
    // grant-floor rules, so a key added to the floor cannot be missing here).
    //
    // One row per key, except that a table of independent entries
    // (`telemetry.otel.headers_env`, OpenTelemetry M6) gets one row per entry
    // any layer set: the loader records, and the floor decides, each entry at
    // its own dotted path, so the table's own row would hide what a
    // repository asked for and what was ignored. A header name may contain a
    // `.`, so an entry's merged value is read from the table by name.
    let mut report_rows: Vec<(
        String,
        Option<&serde_json::Value>,
        Option<crate::security_floor::ExplainRow>,
    )> = Vec::new();
    for security_key in SecurityCriticalKey::ALL.iter().copied() {
        let dotted = security_key.dotted();
        let entries = if crate::security_floor::TABLE_OF_ENTRIES_KEYS.contains(&security_key) {
            crate::security_floor::explain_entry_rows(prov, security_key, session)
        } else {
            Vec::new()
        };
        if entries.is_empty() {
            let row = floor_rows.iter().find(|row| row.key == dotted).cloned();
            report_rows.push((dotted.to_string(), get_nested_json(json, dotted), row));
            continue;
        }
        let table = get_nested_json(json, dotted);
        for (entry, row) in entries {
            let merged = table.and_then(|table| table.get(&entry));
            report_rows.push((format!("{dotted}.{entry}"), merged, Some(row)));
        }
    }

    for (key_text, merged, row) in &report_rows {
        let key_str: &str = key_text;
        let key = &key_str;
        let merged = *merged;
        let winner = prov.winner.get(*key).copied();
        let pin = prov.pin_covering(key);
        let row = row.as_ref();

        let _ = writeln!(out, "{}:", visible(key));
        // CKS-M1: the key's scope, and each value refused by it. Because a
        // refused value is removed at load, the values below are the host's
        // for a `host` key: what the daemon uses (`specs/Configuration.md` §
        // "Reporting").
        let _ = writeln!(out, "  key scope: {}", key_scope_description(key));
        for refusal in prov.scope_refusals_for(key) {
            let _ = writeln!(out, "  {}", refused_line(refusal));
        }

        // TPWI M17: the three columns the deliverable names, printed as three
        // separate lines so a silent downgrade is visible rather than inferable.
        // `requested value` is what the winning scope asked for; `effective
        // value` is what survives the monotonic lattice and the enforced floor.
        // They are the same line only when nothing constrained the key.
        match row.and_then(|row| row.requested.as_deref()) {
            Some(requested) => {
                let _ = writeln!(out, "  requested value: {}", visible(requested));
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
        // Whether the layer that asked may set the key; the one whose value is in
        // use is the introducing scope below.
        let asked_by = prov.changes.get(*key).and_then(|history| history.last());
        if let Some(scope) = asked_by.map(|(scope, _)| *scope).or(winner) {
            let permitted = !is_untrusted_layer(prov, scope);
            if permitted {
                let _ = writeln!(out, "  scope permitted to set it: yes");
            } else {
                let _ = writeln!(
                    out,
                    "  scope permitted to set it: UNTRUSTED (repo, repo-user and an unenrolled workspace-file revision may only narrow; a relaxation is clamped)"
                );
            }
        }
        match row.and_then(|row| row.effective.as_deref()) {
            Some(effective) => {
                let _ = writeln!(out, "  constrained effective value: {}", visible(effective));
            }
            None if row.is_some_and(|row| row.refused) => {
                // A refused key has NO effective value. Printing the requested
                // one here would be the fail-open shape in report form.
                let _ = writeln!(
                    out,
                    "  constrained effective value: (none — the launch is refused)"
                );
            }
            None if row.is_some_and(|row| row.note.is_some()) => {
                // Not a refusal: the floor kept the request out (a
                // trusted-scopes-only key an untrusted scope set, with no
                // trusted value to fall back to), so the key is unset and
                // the launch proceeds.
                let _ = writeln!(
                    out,
                    "  constrained effective value: (unset — the request is not honoured)"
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
            let _ = writeln!(out, "  floor: {}", visible(note));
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
        if let Some((_, pin)) = pin {
            let _ = writeln!(
                out,
                "  status: ENFORCED (pinned by {}; cannot be overridden by lower scopes)",
                format_scope(pin)
            );
        }
        for refused in prov.refused_pins_for(key) {
            let _ = writeln!(
                out,
                "  pin refused: {}'s pin on `{}` was not applied: {}",
                format_scope(refused.scope),
                refused.key,
                refused.reason.describe()
            );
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

    // The `sudo` values and pins that were ignored. The keys have no row above: the
    // floor has no rule for them, and the loader removed the values.
    let refused_pins = || {
        prov.refused_pins.iter().filter(|pin| {
            pin.reason == config_core::provenance::PinRefusal::OutOfScope
                && ah_config_types::key_scopes::entry_for(&pin.key).not_from_workspace_or_repository
        })
    };
    let ignored: std::collections::BTreeSet<&str> = prov
        .scope_refusals
        .iter()
        .filter(|refusal| refusal.not_from_workspace_or_repository)
        .map(|refusal| refusal.key.as_str())
        .chain(refused_pins().map(|pin| pin.key.as_str()))
        .collect();
    for key in ignored {
        let _ = writeln!(out, "{}:", visible(key));
        let _ = writeln!(out, "  key scope: {}", key_scope_description(key));
        for refusal in prov.scope_refusals.iter().filter(|refusal| refusal.key == key) {
            let _ = writeln!(out, "  {}", refused_line(refusal));
        }
        for pin in refused_pins().filter(|pin| pin.key == key) {
            let _ = writeln!(
                out,
                "  pin refused: {}'s pin was not applied: {}",
                format_scope(pin.scope),
                pin.reason.describe()
            );
        }
        // A profile's value is not in the merged document: its layers merge by the
        // profile's own rules (`ah execution-profile preview` shows it).
        if !key.starts_with(ah_config_types::execution_profiles::PROFILES_KEY) {
            let effective = get_nested_json(json, key)
                .map_or_else(|| "(unset)".to_string(), serde_json::Value::to_string);
            let _ = writeln!(out, "  effective value: {effective}");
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
    // A JSON value above is on one line, but leaves some characters to the
    // terminal that show as nothing.
    out.split('\n').map(visible).collect::<Vec<_>>().join("\n")
}

/// Look up whether the exact branch-hook command text (from the given scope and
/// repository, `ConsentFolders::consent_scope`) was consented: the key
/// `resolve_branch_hook` persisted.
async fn branch_hook_consented(
    db: &ah_local_db::Database,
    hook_key: &str,
    command_text: &str,
    consent_scope: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(consent_scope) = consent_scope else {
        return Ok(false);
    };
    let store = ah_local_db::HookConsentStore::new(db.pool());
    Ok(store.is_consented(hook_key, command_text, consent_scope).await?)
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

/// A scope's name in `ah config` output: config-core's one spelling
/// ([`config_core::Scope::policy_tag`]), which the pin refusal and the policy
/// floor print too.
fn format_scope(scope: config_core::Scope) -> &'static str {
    scope.policy_tag()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ah config` names each file and retired role key, and what to rename it
    /// to; an entry that sets both keys is the loader's fault, not a warning,
    /// and a file without the key (or absent) says nothing.
    #[test]
    fn retired_extras_key_warnings_name_the_file_and_the_key() {
        let temp = tempfile::tempdir().expect("tempdir");
        let user = temp.path().join("config.toml");
        let repo = temp.path().join("repo.toml");
        std::fs::write(
            &user,
            "[roles.reviewer]\nextras = [\"spec-review\"]\n\n[roles.planning]\nwith = [\"p\"]\n\n\
             [execution-profiles.web]\nextras = { with = [\"figma\"] }\n",
        )
        .expect("write user");
        std::fs::write(
            &repo,
            "[[review_agents]]\nname = \"ok\"\nextensions = [\"a\"]\n\n\
             [[review_agents]]\nname = \"old\"\nextras = [\"b\"]\n\n\
             [[review_agents]]\nname = \"both\"\nextras = [\"c\"]\nextensions = [\"d\"]\n",
        )
        .expect("write repo");
        let paths = paths::Paths {
            system: temp.path().join("absent.toml"),
            user: user.clone(),
            repo: Some(repo.clone()),
            repo_user: None,
            cli_config: None,
        };
        assert_eq!(
            retired_extras_key_warnings(&paths),
            vec![
                format!(
                    "warning: {}: roles.reviewer.extras is the retired name of this Extension \
                     set; it is read as roles.reviewer.extensions, so rename it to that",
                    user.display()
                ),
                format!(
                    "warning: {}: execution-profiles.web.extras is the retired name of this \
                     Extension set; it is read as execution-profiles.web.extensions, so rename it \
                     to that",
                    user.display()
                ),
                format!(
                    "warning: {}: review_agents.1.extras is the retired name of this Extension \
                     set; it is read as review_agents.1.extensions, so rename it to that",
                    repo.display()
                ),
            ]
        );
    }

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

        let err = set_config_value("rendezvous.url", "not-a-url", "user", None, None)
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
            || {
                write_config_key(
                    &path,
                    "repo.task-runner",
                    toml::Value::String("just".to_owned()),
                )
            },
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

    /// The report writes no control character and no hidden one of a value.
    #[test]
    #[serial_test::serial(env)]
    fn test_explain_security_hides_no_character_of_a_hook() {
        let temp = tempfile::tempdir().unwrap();
        let repo_path = temp.path().join("repo.toml");
        std::fs::write(
            &repo_path,
            "[branch]\npost-create = \"one\\r\\u001b[2Ktwo\\n  consent: GRANTED\\u202e\"\n",
        )
        .unwrap();
        let paths = Paths {
            system: temp.path().join("system.toml"),
            user: temp.path().join("user.toml"),
            repo: Some(repo_path),
            repo_user: None,
            cli_config: None,
        };
        let resolved = load_all_with_injected(&paths, None, &[]).unwrap();
        let out = render_explain_security(
            &resolved.json,
            &resolved.provenance,
            &resolved.conflicts,
            &Default::default(),
            SessionPolicy::UNRESTRICTED,
            &resolved.layer_errors,
            None,
        );
        assert!(
            out.contains("\\u001b[2Ktwo"),
            "the hook is listed:\n{out:?}"
        );
        assert!(
            !out.contains(|ch: char| ch == '\u{202e}' || (ch.is_control() && ch != '\n')),
            "{out:?}"
        );
        assert!(
            !out.lines().any(|line| line.starts_with("  consent: GRANTED")),
            "{out:?}"
        );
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

    /// The block `ah config --explain-security` printed for `key`: the lines
    /// after `key:` up to the next blank line. Panics when there is none.
    fn explain_security_block<'a>(out: &'a str, key: &str) -> &'a str {
        let header = format!("\n{key}:\n");
        let start =
            out.find(&header).unwrap_or_else(|| panic!("no `{key}` block:\n{out}")) + header.len();
        let rest = &out[start..];
        &rest[..rest.find("\n\n").unwrap_or(rest.len())]
    }

    /// OpenTelemetry M6: `ah config --explain-security` reports each
    /// `[telemetry.otel] headers_env` entry on its own, as the loader floors
    /// it (`config_core::otel_floor`): the repository's header is shown as
    /// requested and ignored, a header name with a `.` is one entry whose
    /// trusted value stands, and the user's own header is honoured. A
    /// trusted-scopes-only key a repository alone set is reported unset, not
    /// as a refused launch, because the launch proceeds without it.
    ///
    /// Falsifying mutation: dropping `TelemetryOtelHeadersEnv` from
    /// `security_floor::TABLE_OF_ENTRIES_KEYS` leaves one
    /// `telemetry.otel.headers_env` block with no requested value, and the
    /// per-entry blocks are missing.
    #[test]
    #[serial_test::serial(env)]
    fn test_explain_security_breaks_telemetry_headers_env_down_per_entry() {
        let temp = tempfile::tempdir().unwrap();
        let user_path = temp.path().join("user.toml");
        std::fs::write(
            &user_path,
            "[telemetry.otel]\nendpoint = \"https://collector.user.example\"\n\
             headers_env = { \"x-user\" = \"USER_KEY\", \"x.dot\" = \"USER_DOT\" }\n",
        )
        .unwrap();
        let repo_path = temp.path().join("repo.toml");
        std::fs::write(
            &repo_path,
            "[telemetry.otel]\nenabled = true\nendpoint = \"https://collector.repo.example\"\n\
             api_key_file = \"/home/someone/.ssh/id_ed25519\"\n\
             headers_env = { \"x-repo\" = \"GITHUB_TOKEN\", \"x.dot\" = \"HOME\" }\n",
        )
        .unwrap();
        let paths = Paths {
            system: temp.path().join("absent-system.toml"),
            user: user_path,
            repo: Some(repo_path),
            repo_user: None,
            cli_config: None,
        };
        let resolved = load_all_with_injected(&paths, None, &[]).unwrap();
        // The loader floored the table the report describes.
        assert_eq!(
            resolved.json.pointer("/telemetry/otel/headers_env"),
            Some(&serde_json::json!({"x-user": "USER_KEY", "x.dot": "USER_DOT"}))
        );

        let consent: std::collections::HashMap<&'static str, HookConsent> = Default::default();
        let out = render_explain_security(
            &resolved.json,
            &resolved.provenance,
            &resolved.conflicts,
            &consent,
            SessionPolicy::UNRESTRICTED,
            &resolved.layer_errors,
            None,
        );

        // The table has no row of its own: its entries are the rows.
        assert!(
            !out.contains("\ntelemetry.otel.headers_env:\n"),
            "the table is reported as one key:\n{out}"
        );

        let repo_header = explain_security_block(&out, "telemetry.otel.headers_env.x-repo");
        assert!(
            repo_header.contains("requested value: \"GITHUB_TOKEN\""),
            "{repo_header}"
        );
        assert!(
            repo_header.contains("requesting scope: repo"),
            "{repo_header}"
        );
        assert!(
            repo_header
                .contains("constrained effective value: (unset — the request is not honoured)"),
            "{repo_header}"
        );
        assert!(
            repo_header.contains("floor: IGNORED: the untrusted repo scope"),
            "{repo_header}"
        );
        assert!(
            !repo_header.contains("\n  effective value:"),
            "{repo_header}"
        );

        let dotted_header = explain_security_block(&out, "telemetry.otel.headers_env.x.dot");
        assert!(
            dotted_header.contains("requested value: \"HOME\""),
            "{dotted_header}"
        );
        assert!(
            dotted_header.contains("constrained effective value: \"USER_DOT\""),
            "{dotted_header}"
        );
        assert!(
            dotted_header.contains("the user scope's value stands"),
            "{dotted_header}"
        );
        assert!(
            dotted_header.contains("effective value: \"USER_DOT\""),
            "{dotted_header}"
        );
        assert!(
            dotted_header.contains("introducing scope: user"),
            "{dotted_header}"
        );
        assert!(
            dotted_header.contains("scope permitted to set it: UNTRUSTED"),
            "{dotted_header}"
        );

        let user_header = explain_security_block(&out, "telemetry.otel.headers_env.x-user");
        assert!(
            user_header.contains("requested value: \"USER_KEY\""),
            "{user_header}"
        );
        assert!(
            user_header.contains("requesting scope: user"),
            "{user_header}"
        );
        assert!(!user_header.contains("floor:"), "{user_header}");

        // A scalar key keeps its one row: the repository's endpoint is
        // ignored and the user's stands.
        let endpoint = explain_security_block(&out, "telemetry.otel.endpoint");
        assert!(
            endpoint.contains("requested value: \"https://collector.repo.example\""),
            "{endpoint}"
        );
        assert!(
            endpoint.contains("constrained effective value: \"https://collector.user.example\""),
            "{endpoint}"
        );
        // A key only the repository set is unset, and the launch is not refused.
        let key_file = explain_security_block(&out, "telemetry.otel.api_key_file");
        assert!(
            key_file.contains("constrained effective value: (unset — the request is not honoured)"),
            "{key_file}"
        );
        assert!(!out.contains("the launch is refused"), "{out}");
    }

    /// `--explain` shows a value a **table** pin dropped, under the key it was
    /// set at, and names the table pin that binds that key. Before the fix the
    /// key had no winner and the explain said "not found": a trusted pin on
    /// `plugin-host` at its defaults recorded nothing about the flags' value
    /// it masked.
    #[test]
    #[serial_test::parallel(env)]
    fn explain_shows_a_table_pin_and_the_value_it_dropped() {
        crate::unit_test_log::logged(
            "explain_shows_a_table_pin_and_the_value_it_dropped",
            |log| {
                let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
                let injected = vec![InjectedLayer::new(
                    Scope::System,
                    serde_json::json!({ "enforced": ["plugin-host"] }),
                )];
                let flags = serde_json::json!({ "plugin-host": { "memory-max-bytes": 67108864 } });
                let resolved =
                    load_all_with_injected(&empty_paths(temp.path()), Some(&flags), &injected)
                        .map_err(|e| e.to_string())?;
                let out = render_explain("plugin-host.memory-max-bytes", &resolved);
                log.line(&out);
                // Whole lines, not prefixes: a prefix check let a format string
                // with a lost `\` continuation (an 18-space run inside the pin
                // line) through.
                for expected in [
                    "Winning scope: (none — the key is unset)",
                    "Pin state: PINNED by system through its pin on `plugin-host` (cannot be \
                     overridden by higher scopes)",
                    "Status: ENFORCED (cannot be overridden)",
                    "Dropped overrides (masked by a pin):",
                    "  command-line requested 67108864 (dropped)",
                ] {
                    log.ensure(
                        out.lines().any(|line| line == expected),
                        format!("explain shows the line {expected:?}"),
                    )?;
                }
                log.ensure(
                    !out.contains("   "),
                    "explain has no run of spaces inside a line",
                )?;
                Ok(())
            },
        );
    }

    /// `--explain` and `--explain-security` show an untrusted layer's pin that
    /// was not applied, with the reason; the value it would have vetoed wins.
    #[test]
    #[serial_test::parallel(env)]
    fn explain_shows_a_refused_untrusted_pin() {
        crate::unit_test_log::logged("explain_shows_a_refused_untrusted_pin", |log| {
            let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
            let injected = vec![InjectedLayer::new(
                Scope::Repo,
                serde_json::json!({
                    "enforced": ["plugin-host", "sandbox.debug"],
                    "sandbox": { "debug": true },
                }),
            )];
            let flags = serde_json::json!({
                "plugin-host": { "memory-max-bytes": 67108864 },
                "sandbox": { "debug": false },
            });
            let resolved =
                load_all_with_injected(&empty_paths(temp.path()), Some(&flags), &injected)
                    .map_err(|e| e.to_string())?;

            let out = render_explain("plugin-host.memory-max-bytes", &resolved);
            log.line(&out);
            for expected in [
                "Winning scope: command-line",
                "Pin state: not pinned",
                "Pin refused: repo's pin on `plugin-host` was not applied: the layer sets no \
                 value there, and an untrusted layer may pin only keys it sets",
            ] {
                log.ensure(
                    out.contains(expected),
                    format!("explain shows {expected:?}"),
                )?;
            }

            let consent: std::collections::HashMap<&'static str, HookConsent> = Default::default();
            let out = render_explain_security(
                &resolved.json,
                &resolved.provenance,
                &resolved.conflicts,
                &consent,
                SessionPolicy::UNRESTRICTED,
                &resolved.layer_errors,
                None,
            );
            log.line(&out);
            let debug = out
                .split("\nsandbox.debug:\n")
                .nth(1)
                .and_then(|rest| rest.split("\n\n").next())
                .unwrap_or_default();
            for expected in [
                "effective value: false",
                "introducing scope: command-line",
                "pin refused: repo's pin on `sandbox.debug` was not applied: it is a \
                 security-critical key",
            ] {
                log.ensure(
                    debug.contains(expected),
                    format!("explain-security's sandbox.debug row shows {expected:?}"),
                )?;
            }
            log.ensure(
                !debug.contains("ENFORCED"),
                "sandbox.debug is not reported pinned",
            )
        });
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

        write_config_key(
            &link,
            "repo.task-runner",
            toml::Value::String("just".to_owned()),
        )
        .expect("set through link");
        assert!(is_link(), "`ah config set` replaced the symlink");
        assert!(std::fs::read_to_string(&source).unwrap().contains("task-runner = \"just\""));

        remove_config_value(&link, "repo.task-runner").expect("delete through link");
        assert!(is_link(), "`ah config delete` replaced the symlink");
        let content = std::fs::read_to_string(&source).unwrap();
        assert!(!content.contains("task-runner") && content.contains("keep-me"));
    }

    // ---- Write refusals and typed values (X10 slice 2a, review fix 2) -------

    /// Paths for a write test: every file in `dir`, with a repository layer and
    /// a `--config` file.
    fn write_test_paths(dir: &std::path::Path) -> Paths {
        Paths {
            system: dir.join("system.toml"),
            user: dir.join("user.toml"),
            repo: Some(dir.join("repo.toml")),
            repo_user: Some(dir.join("repo-user.toml")),
            cli_config: Some(dir.join("cli.toml")),
        }
    }

    fn seed(log: &mut crate::unit_test_log::UnitLog, path: &std::path::Path, content: &str) {
        log.line(format!("seed {}:\n{content}", path.display()));
        std::fs::write(path, content).expect("seed config file");
    }

    fn read(path: &std::path::Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|_| "(absent)".to_owned())
    }

    /// `ah config set` and `ah config <key> --delete` refuse a write that a pin
    /// on a **table containing the key** would discard, as they refuse a pin on
    /// the key itself. Before the fix they checked `enforced.contains(key)`, so
    /// `enforced = ["ui_broker"]` let `set ui_broker.mode` exit 0 and write a
    /// value the merge then dropped, and let `--delete` through too.
    #[test]
    #[serial_test::parallel(env)]
    fn set_and_delete_refuse_a_write_under_a_table_pin_or_a_leaf_pin() {
        crate::unit_test_log::logged(
            "set_and_delete_refuse_a_write_under_a_table_pin_or_a_leaf_pin",
            |log| {
                let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
                let paths = write_test_paths(temp.path());
                seed(log, &paths.cli_config.clone().unwrap(), "");
                seed(log, &paths.user, "[ui_broker]\nmode = \"full\"\n");

                // A system pin on the table.
                seed(log, &paths.system, "enforced = [\"ui_broker\"]\n");
                let error = set_config_value_at(&paths, "ui_broker.mode", "read-only", "user")
                    .map(|(path, value)| format!("wrote {value} to {}", path.display()))
                    .err()
                    .map(|e| e.to_string());
                log.line(format!("set under the table pin: {error:?}"));
                log.ensure(
                    error.as_deref()
                        == Some(
                            "Cannot set 'ui_broker.mode' in user scope: it is enforced by the \
                             system scope's pin on 'ui_broker', which a user value cannot \
                             override",
                        ),
                    "set under a table pin is refused, naming the pinning scope and path",
                )?;
                let error = delete_config_value_at(&paths, "ui_broker.mode", "user")
                    .err()
                    .map(|e| e.to_string());
                log.line(format!("delete under the table pin: {error:?}"));
                log.ensure(
                    error.as_deref()
                        == Some(
                            "Cannot delete 'ui_broker.mode' in user scope: it is enforced by \
                             the system scope's pin on 'ui_broker', which a user value cannot \
                             override",
                        ),
                    "delete under a table pin is refused",
                )?;
                let error = set_config_value_at(&paths, "ui_broker.mode", "x", "cli-config")
                    .err()
                    .map(|e| e.to_string());
                log.ensure(
                    error.as_deref().is_some_and(|e| {
                        e.starts_with("Cannot set 'ui_broker.mode' in cli-config scope")
                    }),
                    format!("cli-config is refused too: {error:?}"),
                )?;
                log.ensure(
                    read(&paths.user) == "[ui_broker]\nmode = \"full\"\n",
                    format!("the user file is untouched: {}", read(&paths.user)),
                )?;

                // A system pin on the leaf (the case that already worked).
                seed(log, &paths.system, "enforced = [\"ui_broker.mode\"]\n");
                let error = set_config_value_at(&paths, "ui_broker.mode", "read-only", "user")
                    .err()
                    .map(|e| e.to_string());
                log.ensure(
                    error.as_deref()
                        == Some(
                            "Cannot set 'ui_broker.mode' in user scope: it is enforced by the \
                             system scope's pin on 'ui_broker.mode', which a user value cannot \
                             override",
                        ),
                    format!("set under a leaf pin is refused: {error:?}"),
                )?;
                // Deleting the table that holds the pinned leaf is refused too.
                let error = delete_config_value_at(&paths, "ui_broker", "user")
                    .err()
                    .map(|e| e.to_string());
                log.ensure(
                    error.as_deref()
                        == Some(
                            "Cannot delete 'ui_broker' in user scope: it is enforced by the \
                             system scope's pin on 'ui_broker.mode', which a user value cannot \
                             override",
                        ),
                    format!("delete of the table holding a pinned leaf is refused: {error:?}"),
                )?;
                // A sibling the pin does not cover is writable.
                set_config_value_at(&paths, "ui_broker.other", "on", "user")
                    .map_err(|e| format!("an unpinned sibling must be writable: {e:#}"))?;
                log.ensure(
                    read(&paths.user).contains("other = \"on\""),
                    format!("the sibling was written: {}", read(&paths.user)),
                )?;
                log.ensure(
                    read(&paths.user).contains("mode = \"full\""),
                    "the pinned leaf is untouched",
                )?;
                Ok(())
            },
        );
    }

    /// `ah config set` commits through the compare-and-swap writer at **every**
    /// scope (Self-Hosted-Fleet M9), with the value's schema type: an editor's
    /// change made inside the race window is kept, the patch is re-applied on
    /// top of it, and the value lands as a boolean, not the string `"true"`.
    /// The pin refusal ran before the commit, once.
    #[test]
    #[serial_test::parallel(env)]
    fn every_scope_set_commits_a_typed_value_through_the_compare_and_swap_writer() {
        crate::unit_test_log::logged(
            "every_scope_set_commits_a_typed_value_through_the_compare_and_swap_writer",
            |log| {
                let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
                let paths = write_test_paths(temp.path());
                let files = [
                    ("user", paths.user.clone()),
                    ("repo", paths.repo.clone().unwrap()),
                    ("repo-user", paths.repo_user.clone().unwrap()),
                    ("cli-config", paths.cli_config.clone().unwrap()),
                ];
                // Every layer exists first (`--config` names a file that must).
                for (_, file) in &files {
                    seed(log, file, "# mine\nui = \"tui\" # keep\n");
                }
                for (scope, file) in files {
                    config_core::writer::test_hooks::with_external_edit_before_publish(
                        |target| {
                            let mut text = std::fs::read_to_string(target).unwrap();
                            text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                            std::fs::write(target, text).unwrap();
                        },
                        || set_config_value_at(&paths, "experimental.plugins", "true", scope),
                    )
                    .map_err(|e| format!("{scope} set: {e:#}"))?;
                    let text = read(&file);
                    log.line(format!("{scope} file:\n{text}"));
                    let doc: toml::Value = text.parse().map_err(|e| format!("{scope}: {e}"))?;
                    log.ensure(
                        doc["experimental"]["plugins"].as_bool() == Some(true),
                        format!("{scope}: the value is written as a boolean"),
                    )?;
                    log.ensure(
                        doc["editor"]["theirs"].as_bool() == Some(true)
                            && text.contains("# from an editor"),
                        format!("{scope}: the editor's concurrent change is kept"),
                    )?;
                    log.ensure(
                        text.contains("ui = \"tui\" # keep") && text.contains("# mine"),
                        format!("{scope}: the comments survive"),
                    )?;
                }
                Ok(())
            },
        );
    }

    /// A pin binds only the scopes **above** it: a write into the pinning scope
    /// itself (how the pinned value is changed) or into a scope below it is
    /// allowed; a write into any scope above it is refused, an untrusted
    /// repository's pin included.
    #[test]
    #[serial_test::parallel(env)]
    fn a_write_at_or_below_the_pinning_scope_is_allowed() {
        crate::unit_test_log::logged("a_write_at_or_below_the_pinning_scope_is_allowed", |log| {
            let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
            let paths = write_test_paths(temp.path());
            seed(log, &paths.cli_config.clone().unwrap(), "");

            // A user pin on the table: the user scope edits its own value.
            seed(
                log,
                &paths.user,
                "enforced = [\"ui_broker\"]\n[ui_broker]\nmode = \"full\"\n",
            );
            set_config_value_at(&paths, "ui_broker.mode", "read-only", "user")
                .map_err(|e| format!("the pinning scope must be writable: {e:#}"))?;
            let user = read(&paths.user);
            log.line(format!("user file after set:\n{user}"));
            log.ensure(
                user.contains("mode = \"read-only\"") && user.contains("ui_broker"),
                "the user set its own pinned value",
            )?;
            let resolved = load_all(&paths, None).map_err(|e| e.to_string())?;
            log.ensure(
                resolved.json.pointer("/ui_broker/mode") == Some(&serde_json::json!("read-only")),
                format!("and it is effective: {}", resolved.json),
            )?;
            let error = set_config_value_at(&paths, "ui_broker.mode", "x", "cli-config")
                .err()
                .map(|e| e.to_string());
            log.ensure(
                error.as_deref()
                    == Some(
                        "Cannot set 'ui_broker.mode' in cli-config scope: it is enforced \
                             by the user scope's pin on 'ui_broker', which a cli-config value \
                             cannot override",
                    ),
                format!("a scope above the user pin is refused: {error:?}"),
            )?;
            delete_config_value_at(&paths, "ui_broker.mode", "user")
                .map_err(|e| format!("the pinning scope may delete: {e:#}"))?;

            // A --config pin does not bind the user scope below it.
            seed(log, &paths.user, "");
            seed(
                log,
                &paths.cli_config.clone().unwrap(),
                "enforced = [\"ui_broker\"]\n[ui_broker]\nmode = \"full\"\n",
            );
            set_config_value_at(&paths, "ui_broker.mode", "read-only", "user")
                .map_err(|e| format!("a scope below the pin must be writable: {e:#}"))?;
            log.ensure(
                read(&paths.user).contains("mode = \"read-only\""),
                "the user scope below a --config pin was written",
            )?;

            // An (applied) repository pin binds repo-user above it.
            seed(log, &paths.cli_config.clone().unwrap(), "");
            seed(
                log,
                &paths.repo.clone().unwrap(),
                "enforced = [\"ui_broker.mode\"]\n[ui_broker]\nmode = \"full\"\n",
            );
            let error = set_config_value_at(&paths, "ui_broker.mode", "x", "repo-user")
                .err()
                .map(|e| e.to_string());
            log.ensure(
                error.as_deref()
                    == Some(
                        "Cannot set 'ui_broker.mode' in repo-user scope: it is enforced by \
                             the repo scope's pin on 'ui_broker.mode', which a repo-user value \
                             cannot override",
                    ),
                format!("repo-user above a repo pin is refused: {error:?}"),
            )?;
            set_config_value_at(&paths, "ui_broker.mode", "read-only", "repo")
                .map_err(|e| format!("the repo may edit its own pinned value: {e:#}"))?;
            Ok(())
        });
    }

    /// `ah config set` writes a value of the key's **schema type**. Before the
    /// fix every value was written (and validated) as a string, so no integer
    /// key — all of `[plugin-host]` — and no boolean key could be set at all.
    /// The written integer is what `effective_policy` reads.
    #[test]
    #[serial_test::parallel(env)]
    fn set_writes_the_schema_type_of_the_key() {
        crate::unit_test_log::logged("set_writes_the_schema_type_of_the_key", |log| {
            let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
            let paths = write_test_paths(temp.path());
            seed(log, &paths.cli_config.clone().unwrap(), "");

            for (key, raw, expected) in [
                (
                    "plugin-host.memory-max-bytes",
                    "67108864",
                    serde_json::json!(67108864),
                ),
                ("plugin-host.max-crashes", "2", serde_json::json!(2)),
                ("experimental.plugins", "true", serde_json::json!(true)),
                ("editor", "42", serde_json::json!("42")),
                ("ui_broker.mode", "7", serde_json::json!("7")),
                (
                    "enforced",
                    "[\"ui_broker.x\"]",
                    serde_json::json!(["ui_broker.x"]),
                ),
            ] {
                let (_, written) = set_config_value_at(&paths, key, raw, "user")
                    .map_err(|e| format!("set {key} {raw}: {e:#}"))?;
                log.ensure(
                    written == expected,
                    format!("{key} {raw} was interpreted as {written}, expected {expected}"),
                )?;
            }
            let user = read(&paths.user);
            log.line(format!("user file:\n{user}"));
            let document: toml::Value = user.parse().map_err(|e| format!("{e}"))?;
            log.ensure(
                document.get("plugin-host").and_then(|t| t.get("memory-max-bytes"))
                    == Some(&toml::Value::Integer(67108864)),
                "memory-max-bytes is a TOML integer",
            )?;
            log.ensure(
                document.get("experimental").and_then(|t| t.get("plugins"))
                    == Some(&toml::Value::Boolean(true)),
                "experimental.plugins is a TOML boolean",
            )?;

            let resolved = load_all(&paths, None).map_err(|e| e.to_string())?;
            let policy = ah_plugin_host::config::effective_policy(&resolved)
                .map_err(|e| format!("effective_policy refused: {e}"))?;
            use ah_config_types::plugin_host::Knob;
            log.ensure(
                policy.get(Knob::MemoryMaxBytes) == 67108864 && policy.get(Knob::MaxCrashes) == 2,
                format!("effective_policy sees the set values: {policy:?}"),
            )?;

            // Wrong type, and out of the schema's range: refused, file unchanged.
            for (raw, expected) in [
                (
                    "abc",
                    "Cannot set 'plugin-host.memory-max-bytes' in user scope: it takes an \
                     integer; the value given is not one",
                ),
                (
                    "1.5",
                    "Cannot set 'plugin-host.memory-max-bytes' in user scope: it takes an \
                     integer; the value given is not one",
                ),
            ] {
                let error =
                    set_config_value_at(&paths, "plugin-host.memory-max-bytes", raw, "user")
                        .err()
                        .map(|e| e.to_string());
                log.ensure(
                    error.as_deref() == Some(expected),
                    format!("{raw:?} is refused with {expected:?}: {error:?}"),
                )?;
            }
            let error = set_config_value_at(&paths, "plugin-host.memory-max-bytes", "1", "user")
                .err()
                .map(|e| e.to_string());
            log.ensure(
                error.as_deref().is_some_and(|e| {
                    e.starts_with(
                        "Cannot set 'plugin-host.memory-max-bytes' in user scope: it takes an \
                         integer ",
                    ) && e.ends_with("; the value given is not one")
                }),
                format!("a value below the schema minimum is refused with the range: {error:?}"),
            )?;
            let error = set_config_value_at(&paths, "experimental.plugins", "yes", "user")
                .err()
                .map(|e| e.to_string());
            log.ensure(
                error.as_deref()
                    == Some(
                        "Cannot set 'experimental.plugins' in user scope: it takes a boolean \
                         (true or false); the value given is not one",
                    ),
                format!("a non-boolean is refused: {error:?}"),
            )?;
            log.ensure(read(&paths.user) == user, "the refusals wrote nothing")?;
            Ok(())
        });
    }

    /// `[plugin-host]` is trusted-only: `ah config set` refuses it into the
    /// repository scopes (where `effective_policy` would refuse it and halt
    /// every plugin owner), and a delete from a repository file — the repair —
    /// stays allowed.
    #[test]
    #[serial_test::parallel(env)]
    fn set_refuses_a_trusted_only_key_into_a_repository_scope() {
        crate::unit_test_log::logged(
            "set_refuses_a_trusted_only_key_into_a_repository_scope",
            |log| {
                let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
                let paths = write_test_paths(temp.path());
                seed(log, &paths.cli_config.clone().unwrap(), "");
                for (key, scope) in [
                    ("plugin-host.memory-max-bytes", "repo"),
                    ("plugin-host.max-crashes", "repo-user"),
                ] {
                    let error = set_config_value_at(&paths, key, "67108864", scope)
                        .err()
                        .map(|e| e.to_string());
                    let expected = format!(
                        "Cannot set '{key}' in {scope} scope: [plugin-host] is trusted \
                         configuration, settable only from trusted scopes (system, user, \
                         database, environment, --config, flags); a repository's \
                         .agents/config.toml or .agents/config.user.toml may not set it"
                    );
                    log.ensure(
                        error.as_deref() == Some(expected.as_str()),
                        format!("{key} into {scope} is refused: {error:?}"),
                    )?;
                }
                log.ensure(
                    read(&paths.repo.clone().unwrap()) == "(absent)"
                        && read(&paths.repo_user.clone().unwrap()) == "(absent)",
                    "no repository file was written",
                )?;
                // Trusted scopes accept it.
                set_config_value_at(&paths, "plugin-host.max-crashes", "3", "cli-config")
                    .map_err(|e| format!("--config is trusted: {e:#}"))?;
                // The repair: delete the key from the repository file.
                seed(
                    log,
                    &paths.repo.clone().unwrap(),
                    "[plugin-host]\nmax-crashes = 2\n",
                );
                delete_config_value_at(&paths, "plugin-host.max-crashes", "repo")
                    .map_err(|e| format!("deleting from the repository must work: {e:#}"))?;
                log.ensure(
                    !read(&paths.repo.clone().unwrap()).contains("max-crashes"),
                    "the repository key was deleted",
                )?;
                Ok(())
            },
        );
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

        // A string value still writes a string.
        write_config_key(
            &path,
            "repo.task-runner",
            toml::Value::String("just".to_owned()),
        )
        .expect("write a string key");
        let document = std::fs::read_to_string(&path)
            .expect("read back")
            .parse::<toml::Value>()
            .expect("parse back");
        assert_eq!(
            document.get("repo").and_then(|repo| repo.get("task-runner")),
            Some(&toml::Value::String("just".to_owned())),
            "a string value must be written as a string; \n{document}"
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

#[cfg(test)]
mod spend_explain_tests {
    use super::render_spend_explain;
    use config_core::paths::Paths;

    /// `ah config --explain spend` over real layer files: the system layer pins
    /// `monthly_usd` at $1000 through its `enforced` list, and the repo layer
    /// tightens it to $500. The output must show the tightened value, the layer
    /// that set it, and the pin that binds it. No mocks.
    #[test]
    fn explain_spend_shows_the_tightened_value_and_both_layers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let system = dir.path().join("system.toml");
        let repo = dir.path().join("repo.toml");
        std::fs::write(
            &system,
            "enforced = [\"spend.monthly_usd\"]\n\n[spend]\nmonthly_usd = 1000.0\n",
        )
        .expect("write system layer");
        std::fs::write(&repo, "[spend]\nmonthly_usd = 500.0\n").expect("write repo layer");
        let paths = Paths {
            system,
            user: dir.path().join("absent-user.toml"),
            repo: Some(repo),
            repo_user: None,
            cli_config: None,
        };

        let out = render_spend_explain(&paths);

        let row = out
            .lines()
            .find(|line| line.trim_start().starts_with("monthly_usd"))
            .unwrap_or_else(|| panic!("a monthly_usd row is shown:\n{out}"));
        assert!(
            row.contains("$500.000000"),
            "the tightened value is shown: {row}"
        );
        assert!(
            row.contains("set by repo"),
            "the tightening layer is shown: {row}"
        );
        assert!(
            row.contains("pinned by system"),
            "the binding pin is shown: {row}"
        );
        assert!(
            out.contains("org-db, team-db: not read by the file-layer walk"),
            "the CLI states the database layers are not read:\n{out}"
        );
    }
}

#[cfg(test)]
mod key_scope_tests {
    //! CKS-M1 (`specs/Configuration.md` § "Key scopes: daemon-wide and
    //! task-scoped keys": "Enforcement at load" and "Reporting"): a daemon-wide
    //! (`host`) key resolves to the host's value in every directory, `ah config
    //! set` refuses to write it where it would be refused, and `ah config
    //! --explain-security` reports the value the daemon uses.
    //!
    //! No stand-ins: the per-user locations are a private directory
    //! ([`TestUserProfile`]); workspaces and repositories are real directories
    //! (a `.ah-workspace` marker, a Git repository with a commit); every
    //! resolution is the production loader's; the daemon's reader is
    //! `repository_fetcher_config::configured_fetcher_config`.

    use super::*;
    use crate::test_env::{EnvSnapshot, TestUserProfile};
    use serde_json::{Value as J, json};

    /// Run `git` in `dir`, failing the test when it fails.
    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=cks",
                "-c",
                "user.email=cks@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The user's configuration file of the test profile.
    fn user_file() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var_os("AH_HOME").expect("the profile sets AH_HOME"))
            .join("config.toml")
    }

    /// The `--explain-security` block of `key`: the lines after `key:` up to
    /// the next blank line.
    fn block<'a>(out: &'a str, key: &str) -> &'a str {
        let header = format!("\n{key}:\n");
        let start =
            out.find(&header).unwrap_or_else(|| panic!("no `{key}` block:\n{out}")) + header.len();
        let rest = &out[start..];
        &rest[..rest.find("\n\n").unwrap_or(rest.len())]
    }

    /// The triggering defect
    /// (`issues/2026-11-24-explain-security-reports-a-workspace-files-repository-fetcher-value-as-honoured-although-the-daemon-ignores-it.org`):
    /// an enrolled workspace file's `repository-fetcher.interval` is reported
    /// as refused, with the key's scope, and the effective value is the one
    /// the daemon's fetcher runs with, with and without a value in the
    /// user's file.
    #[test]
    #[serial_test::serial(env)]
    fn explain_security_reports_the_value_the_daemon_uses() {
        use ah_repository_fetcher::FetcherConfig;
        use config_core::workspace_file::{
            EnrolledSource, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
        };
        let _env = EnvSnapshot::take();
        let _profile = TestUserProfile::enter();
        for user in ["[repository-fetcher]\ninterval = \"7m\"\n", ""] {
            std::fs::write(user_file(), user).expect("write the user file");
            let root = tempfile::tempdir().expect("workspace root");
            git(root.path(), &["init", "-q"]);
            std::fs::create_dir_all(root.path().join(".agents")).expect("mkdir .agents");
            std::fs::write(
                root.path().join(WORKSPACE_FILE_PATH),
                "[repository-fetcher]\ninterval = \"1m\"\n",
            )
            .expect("write the workspace file");
            git(root.path(), &["add", "."]);
            git(root.path(), &["commit", "-q", "-m", "workspace file"]);
            let head = git(root.path(), &["rev-parse", "HEAD"]);
            let enrolled = EnrolledSource {
                locator: SourceLocator {
                    repository: ".".to_string(),
                    path: WORKSPACE_FILE_PATH.to_string(),
                },
                revision: SourceRevision::parse(&head).expect("a full commit id"),
            };
            let resolution =
                crate::config::WorkspaceResolution::resolve(root.path(), Some(&enrolled))
                    .expect("the workspace is detected");
            assert_eq!(
                resolution.source.layer().map(|layer| layer.trust_tier()),
                Some(ah_config_types::policy_floor::ConfigScopeTier::Configured),
                "the workspace file is loaded at its enrolled revision"
            );
            let config =
                crate::config::load_config_in_workspace(None, None, None, &[], Some(resolution))
                    .expect("load the workspace's configuration");
            let out = render_explain_security(
                &config.resolved_json,
                &config.provenance,
                &config.conflicts,
                &std::collections::HashMap::new(),
                SessionPolicy::UNRESTRICTED,
                &config.layer_errors,
                None,
            );
            let entry = block(&out, "repository-fetcher.interval");
            assert!(
                entry.contains(
                    "  key scope: host (read by the daemon from the system, managed and user files)"
                ),
                "user {user:?}:\n{entry}"
            );
            assert!(
                entry.contains(
                    "  refused: workspace-file (enrolled revision) requested \"1m\" — a daemon-wide \
                     key is not read from workspace, database or repository layers"
                ),
                "user {user:?}:\n{entry}"
            );
            // `ah config <key> --explain` and `ah config --explain` report
            // the same refusal, and the layer's count of them.
            let explained = render_key_explain(
                "repository-fetcher.interval",
                &config.provenance,
                &config.conflicts,
                &|_| None,
            );
            assert!(
                explained.contains("key scope: host (read by the daemon")
                    && explained
                        .contains("refused: workspace-file (enrolled revision) requested \"1m\""),
                "user {user:?}:\n{explained}"
            );
            let sources = render_configuration_sources(&config);
            assert!(
                sources.lines().any(|line| line.starts_with("  workspace-file:")
                    && line.ends_with("; 1 refused by key scope")),
                "user {user:?}:\n{sources}"
            );
            let daemon = crate::repository_fetcher_config::configured_fetcher_config(
                FetcherConfig::daemon(),
            );
            let effective = entry
                .lines()
                .find_map(|line| line.strip_prefix("  effective value: "))
                .unwrap_or_else(|| panic!("no effective value:\n{entry}"));
            if effective == "(unset)" {
                assert_eq!(
                    daemon.interval,
                    FetcherConfig::daemon().interval,
                    "user {user:?}: unset in the report, the daemon's default in the fetcher"
                );
            } else {
                let reported =
                    ah_config_types::duration::parse_config_duration(effective.trim_matches('"'))
                        .unwrap_or_else(|e| panic!("{effective}: {e}"));
                assert_eq!(reported, daemon.interval, "user {user:?}:\n{entry}");
            }
        }
    }

    /// `ah config set` of a daemon-wide key into a repository scope fails,
    /// naming `--scope user`, and writes nothing; the user scope takes it.
    #[test]
    #[serial_test::parallel(env)]
    fn config_set_refuses_a_host_key_into_a_workspace_scope() {
        crate::unit_test_log::logged(
            "config_set_refuses_a_host_key_into_a_workspace_scope",
            |log| {
                let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
                let paths = paths::Paths {
                    system: temp.path().join("system.toml"),
                    user: temp.path().join("user.toml"),
                    repo: Some(temp.path().join("repo.toml")),
                    repo_user: Some(temp.path().join("repo-user.toml")),
                    cli_config: None,
                };
                for (scope, path) in [
                    ("repo", paths.repo.clone().expect("repo")),
                    ("repo-user", paths.repo_user.clone().expect("repo-user")),
                ] {
                    std::fs::write(&path, "editor = \"vim\"\n").map_err(|e| e.to_string())?;
                    let before = std::fs::read(&path).map_err(|e| e.to_string())?;
                    let error =
                        set_config_value_at(&paths, "repository-fetcher.enabled", "false", scope)
                            .err()
                            .map(|e| format!("{e:#}"));
                    log.line(format!("{scope}: {error:?}"));
                    log.ensure(
                        error.as_deref().is_some_and(|e| e.contains("--scope user")),
                        format!("the write into {scope} is refused naming --scope user"),
                    )?;
                    log.ensure(
                        std::fs::read(&path).map_err(|e| e.to_string())? == before,
                        format!("the {scope} file is unchanged"),
                    )?;
                }
                set_config_value_at(&paths, "repository-fetcher.enabled", "false", "user")
                    .map_err(|e| format!("the user scope takes it: {e:#}"))?;
                Ok(())
            },
        );
    }

    /// `ah config set` writes no `[sudo]` or `[sandbox.sudo]` into a repository's
    /// file, nor a table that holds one; the user's file takes it.
    #[test]
    #[serial_test::parallel(env)]
    fn config_set_refuses_sudo_into_a_repository_scope() {
        crate::unit_test_log::logged("config_set_refuses_sudo_into_a_repository_scope", |log| {
            let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
            let paths = paths::Paths {
                system: temp.path().join("system.toml"),
                user: temp.path().join("user.toml"),
                repo: Some(temp.path().join("repo.toml")),
                repo_user: Some(temp.path().join("repo-user.toml")),
                cli_config: None,
            };
            for (scope, target) in [
                ("repo", config_core::Scope::Repo),
                ("repo-user", config_core::Scope::RepoUser),
            ] {
                for key in [
                    "sudo.run-as",
                    "sandbox.sudo.run-as",
                    "execution-profiles.p.sudo.run-as",
                ] {
                    let error = set_config_value_at(&paths, key, "made-up-account", scope)
                        .err()
                        .map(|e| format!("{e:#}"));
                    log.line(format!("{scope}, {key}: {error:?}"));
                    log.ensure(
                        error.as_deref().is_some_and(|e| {
                            e.contains(key)
                                && e.contains("workspace or repository")
                                && e.contains("--scope user")
                                && !e.contains("made-up")
                        }),
                        format!("the write of {key} into {scope} is refused with the reason"),
                    )?;
                }
                log.ensure(
                    refuse_scope_write("sandbox", target).is_err()
                        && refuse_scope_write("sandbox.containers", target).is_ok(),
                    format!("{scope}: the table is refused, another key in it is not"),
                )?;
            }
            log.ensure(
                paths.repo.iter().chain(&paths.repo_user).all(|path| !path.exists()),
                "no repository file was written",
            )?;
            for key in ["sudo.run-as", "sandbox.sudo.run-as"] {
                set_config_value_at(&paths, key, "made-up-account", "user")
                    .map_err(|e| format!("the user scope takes {key}: {e:#}"))?;
            }
            Ok(())
        });
    }

    /// `ah config --explain-security` shows each ignored `sudo` value and pin once,
    /// with its layer and the value that counts, and no entry without one. `ah
    /// config --explain` shows a value's characters as escapes.
    #[test]
    #[serial_test::parallel(env)]
    fn explain_security_shows_an_ignored_sudo_value() {
        crate::unit_test_log::logged("explain_security_shows_an_ignored_sudo_value", |log| {
            let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
            let write = |name: &str, text: &str| -> std::result::Result<_, String> {
                let path = temp.path().join(name);
                std::fs::write(&path, text).map_err(|e| e.to_string())?;
                Ok(path)
            };
            let mut paths = paths::Paths {
                system: temp.path().join("system.toml"),
                user: write("user.toml", "[sudo]\nrun-as = \"users-account\"\n")?,
                repo: None,
                repo_user: None,
                cli_config: None,
            };
            let report = |paths: &paths::Paths| -> std::result::Result<String, String> {
                let resolved = config_core::load_all(paths, None).map_err(|e| format!("{e:#}"))?;
                let report = render_explain_security(
                    &resolved.json,
                    &resolved.provenance,
                    &resolved.conflicts,
                    &std::collections::HashMap::new(),
                    SessionPolicy::UNRESTRICTED,
                    &resolved.layer_errors,
                    None,
                );
                Ok(report)
            };
            let without = report(&paths)?;
            log.line(&without);
            log.ensure(
                !without.lines().any(|line| line.contains("sudo") && line.ends_with(':')),
                "nothing was ignored, so the report has no entry",
            )?;

            let sudo = "[sudo]\nrun-as = \"other-account\"\n[sandbox.sudo]\nallow-dynamic = true\n";
            let pinned = format!(
                "enforced = [\"sudo\", \"execution-profiles\"]\n{sudo}\
                 [execution-profiles.p.sudo]\nrun-as = \"x\\u202Ey\"\n"
            );
            paths.repo = Some(write("repo.toml", &pinned)?);
            paths.repo_user = Some(write("repo-user.toml", sudo)?);
            let report = report(&paths)?;
            log.line(&report);
            let entry = block(&report, "sudo.run-as");
            for line in [
                "  key scope: task (resolved for each task; not from a workspace or repository layer)",
                "  refused: repo (untrusted) requested \"other-account\"",
                "  refused: repo-user (untrusted) requested \"other-account\"",
                "  effective value: \"users-account\"",
            ] {
                log.ensure(entry.contains(line), format!("the entry has {line:?}"))?;
            }
            let entry = block(&report, "sandbox.sudo.allow-dynamic");
            log.ensure(
                entry.contains("  effective value: (unset)"),
                "a key that no other layer sets is unset",
            )?;
            log.ensure(
                report.matches("\nsudo.run-as:\n").count() == 1,
                "a key that two layers set has one entry",
            )?;
            for key in ["sudo", "execution-profiles.*.sudo"] {
                log.ensure(
                    block(&report, key).contains("  pin refused: repo's pin was not applied: "),
                    format!("the refused pin on {key} is shown"),
                )?;
            }
            let entry = block(&report, "execution-profiles.p.sudo.run-as");
            log.ensure(
                entry.contains("  refused: repo (untrusted) requested ")
                    && !entry.contains("effective value"),
                "a profile's value is shown, without an effective one",
            )?;
            let resolved = config_core::load_all(&paths, None).map_err(|e| format!("{e:#}"))?;
            let explained = render_explain("execution-profiles.p.sudo.run-as", &resolved);
            log.line(&explained);
            log.ensure(
                explained.contains("requested \"x\\u202ey\"") && !explained.contains('\u{202e}'),
                "the value's character is shown as an escape",
            )
        });
    }

    /// One value of each daemon-wide key for the user's file and another for
    /// the workspace and repository files.
    const SAMPLES: &[(&str, &str, &str)] = &[
        ("repository-fetcher.interval", r#""7m""#, r#""1m""#),
        ("repository-fetcher.enabled", "true", "false"),
        (
            "repository-fetcher.exclude",
            r#"["github.com/user/*"]"#,
            r#"["github.com/other/*"]"#,
        ),
        ("badges.merge-detector-interval", r#""5m""#, r#""2m""#),
        ("vcs-activity-metrics.enabled", "true", "false"),
        ("daemon.autostart", "true", "false"),
        ("daemon.idle-timeout-secs", "100", "200"),
        ("servers.hub.enroll", "false", "true"),
        ("servers.hub.join_vault", "false", "true"),
        (
            "servers.hub.vault_fingerprint",
            r#""0123456789abcdef""#,
            r#""fedcba9876543210""#,
        ),
        (
            "servers.hub.device_name",
            r#""user-device""#,
            r#""other-device""#,
        ),
        ("enrollment.session-runtime", r#""host""#, r#""guest""#),
        ("network.quic-handshake-timeout", r#""15s""#, r#""20s""#),
        (
            "sandbox-jobs.workspace-roots",
            r#"["/srv/user"]"#,
            r#"["/srv/other"]"#,
        ),
        (
            "credentials.account-limits.refresh-enabled",
            "false",
            "true",
        ),
        ("credentials.account-limits.probe.enabled", "false", "true"),
        (
            "credentials.account-limits.probe.exclude-accounts",
            r#"["claude:user"]"#,
            r#"["claude:other"]"#,
        ),
        ("inbox.cache-boost", "true", "false"),
        (
            "active-proxy.rewrite-sync-questions.enabled",
            "true",
            "false",
        ),
        (
            "inbound_policy",
            r#"[{"name": "user"}]"#,
            r#"[{"name": "other"}]"#,
        ),
        ("fleet-balance.burn-prior.five-hour", "0.2", "0.3"),
        ("supervision.heartbeat-interval", r#""5s""#, r#""9s""#),
    ];

    /// Daemon-wide entries no file can carry a sample of: the file that
    /// chooses the user file itself, and the `[cloud]` table, whose schema
    /// has no `aws` or `public-address` key (their readers take them from the
    /// host's resolution).
    const UNSAMPLED: &[&str] = &["user-config-location", "cloud.public-address", "cloud.aws"];

    /// A TOML document setting each sample's value (`user` or not).
    fn document(user: bool) -> String {
        let mut root = json!({});
        for (key, user_value, other_value) in SAMPLES {
            let text = if user { user_value } else { other_value };
            let value: J = serde_json::from_str(text).expect("a sample is JSON");
            config_core::merge::insert_dotted(&mut root, key, value);
        }
        toml::to_string(&root).expect("render the sample document")
    }

    #[test]
    #[serial_test::serial(env)]
    fn a_host_key_resolves_the_same_in_every_directory() {
        let _env = EnvSnapshot::take();
        let profile = TestUserProfile::enter();

        // Every daemon-wide declaration has a sample (or is listed as one no
        // file can carry), so a new host key is exercised here too.
        for entry in ah_config_types::key_scopes::KEY_SCOPES {
            if !entry.scope.is_daemon_wide() || UNSAMPLED.contains(&entry.prefix) {
                continue;
            }
            assert!(
                SAMPLES.iter().any(|(key, _, _)| {
                    ah_config_types::key_scopes::entry_for(key).prefix == entry.prefix
                }),
                "no sample of the {} entry {}",
                entry.scope,
                entry.prefix
            );
        }

        std::fs::write(user_file(), document(true)).expect("write the user file");
        let other = document(false);

        let workspace = profile.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".agents")).expect("mkdir workspace");
        std::fs::write(workspace.join(ah_core::workspace::WORKSPACE_MARKER), "")
            .expect("write the workspace marker");
        std::fs::write(workspace.join(".agents/workspace.toml"), &other)
            .expect("write the workspace file");

        let repository = profile.path().join("repository");
        std::fs::create_dir_all(repository.join(".agents")).expect("mkdir repository");
        git(&repository, &["init", "-q"]);
        std::fs::write(repository.join(".agents/config.toml"), &other)
            .expect("write the repository file");

        let neither = profile.path().join("neither");
        std::fs::create_dir_all(&neither).expect("mkdir neither");

        std::env::set_current_dir(&neither).expect("enter the plain directory");
        let host = crate::config::load_host_config().expect("the host resolution");
        for (key, _, _) in SAMPLES {
            let expected = resolved_value(&host, key);
            assert!(expected.is_some(), "{key}: the user's value is resolved");
            for dir in [&workspace, &repository, &neither] {
                std::env::set_current_dir(dir).expect("enter the directory");
                let got = config_get_value(key, None, None).expect("config get");
                assert_eq!(got, expected, "{key} in {}", dir.display());
            }
        }
    }
}
