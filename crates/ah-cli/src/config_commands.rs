// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

//! Configuration management commands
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
            ConfigCommands::Explain { key } => explain_config(&key, global_config).await,
        }
    }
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
    let mut paths = paths::discover_paths(None); // TODO: Get repo root from context
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    println!("Configuration:");
    if let Some(filter) = key_filter {
        // Show specific key
        if let Some(value) = get_nested_value(&resolved.json, filter) {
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
        print_json_with_provenance(&resolved.json, "", show_origin, &resolved.provenance);
    }

    Ok(())
}

async fn get_config_value(key: &str, config_file: Option<&str>) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    if let Some(value) = get_nested_value(&resolved.json, key) {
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
    let mut document = if path.exists() {
        let content = std::fs::read_to_string(path)
            .map_err(|err| anyhow::anyhow!("failed to read config '{}': {err}", path.display()))?;
        if content.trim().is_empty() {
            toml::Value::Table(Default::default())
        } else {
            content.parse::<toml::Value>().map_err(|err| {
                anyhow::anyhow!("failed to parse config '{}': {err}", path.display())
            })?
        }
    } else {
        toml::Value::Table(Default::default())
    };

    insert_toml_dotted(&mut document, key, toml::Value::String(value.to_string()))?;
    let rendered = toml::to_string_pretty(&document)
        .map_err(|err| anyhow::anyhow!("failed to serialize config '{}': {err}", path.display()))?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            anyhow::anyhow!(
                "failed to create config directory '{}': {err}",
                parent.display()
            )
        })?;
    }
    std::fs::write(path, rendered)
        .map_err(|err| anyhow::anyhow!("failed to write config '{}': {err}", path.display()))?;
    Ok(())
}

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

fn remove_config_value(path: &std::path::Path, key: &str) -> Result<()> {
    if !path.exists() {
        anyhow::bail!("configuration file '{}' does not exist", path.display());
    }

    let content = std::fs::read_to_string(path)
        .map_err(|err| anyhow::anyhow!("failed to read config '{}': {err}", path.display()))?;
    let mut document = if content.trim().is_empty() {
        toml::Value::Table(Default::default())
    } else {
        content
            .parse::<toml::Value>()
            .map_err(|err| anyhow::anyhow!("failed to parse config '{}': {err}", path.display()))?
    };

    if !remove_toml_dotted(&mut document, key)? {
        anyhow::bail!(
            "configuration key '{}' not found in {}",
            key,
            path.display()
        );
    }

    let rendered = toml::to_string_pretty(&document)
        .map_err(|err| anyhow::anyhow!("failed to serialize config '{}': {err}", path.display()))?;
    std::fs::write(path, rendered)
        .map_err(|err| anyhow::anyhow!("failed to write config '{}': {err}", path.display()))?;
    Ok(())
}

fn insert_toml_dotted(root: &mut toml::Value, dotted: &str, value: toml::Value) -> Result<()> {
    let parts: Vec<&str> = dotted.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        anyhow::bail!("configuration key '{}' is invalid", dotted);
    }

    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        if !current.is_table() {
            *current = toml::Value::Table(Default::default());
        }
        let table = current
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("configuration key '{}' is invalid", dotted))?;
        current = table
            .entry((*part).to_string())
            .or_insert_with(|| toml::Value::Table(Default::default()));
    }

    let table = current
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("configuration key '{}' is invalid", dotted))?;
    table.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

fn remove_toml_dotted(root: &mut toml::Value, dotted: &str) -> Result<bool> {
    let parts: Vec<&str> = dotted.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        anyhow::bail!("configuration key '{}' is invalid", dotted);
    }

    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        let Some(table) = current.as_table_mut() else {
            return Ok(false);
        };
        let Some(next) = table.get_mut(*part) else {
            return Ok(false);
        };
        current = next;
    }

    let Some(table) = current.as_table_mut() else {
        return Ok(false);
    };
    Ok(table.remove(parts[parts.len() - 1]).is_some())
}

async fn explain_config(key: &str, config_file: Option<&str>) -> Result<()> {
    let mut paths = paths::discover_paths(None);
    if let Some(config_path) = config_file {
        paths.cli_config = Some(std::path::PathBuf::from(config_path));
    }
    let resolved = load_all(&paths, None)?;

    if let Some(scope) = resolved.provenance.winner.get(key) {
        println!("Configuration key: {}", key);
        println!("Winning scope: {}", format_scope(*scope));

        if resolved.provenance.enforced.contains(key) {
            println!("Status: ENFORCED (cannot be overridden)");
        }

        if let Some(changes) = resolved.provenance.changes.get(key) {
            println!("Change history:");
            for (change_scope, value) in changes {
                println!("  {}: {}", format_scope(*change_scope), value);
            }
        }
    } else {
        println!("Configuration key '{}' not found", key);
    }

    Ok(())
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
/// Each entry is a dotted config path; the branch lifecycle hooks additionally
/// report their consent state.
const SECURITY_CRITICAL_KEYS: &[&str] = &[
    "sandbox.mode",
    "sandbox.allow-network",
    "sandbox.debug",
    "sandbox.containers",
    "sandbox.vm",
    "sandbox.allow-kvm",
    "sandbox.rw-paths",
    "sandbox.overlay-paths",
    "sandbox.blacklist-paths",
    "secret-shielding.mode",
    "secret-shielding.patterns",
    "branch.pre-create",
    "branch.post-create",
    // EX3: Extra grants carry code execution, network egress, and secret access,
    // so `[extras] default` is security-critical and obeys the monotonic policy
    // floor (a lower-trust scope may remove/narrow freely but may only add a
    // privileged Extra within the user/org floor). See `crate::extras_resolve`.
    "extras.default",
    // EX7: the install-time trust policy governs whether an unsigned/untrusted
    // Extra may be installed (signature verification). Relaxing it (e.g. to
    // `allow`) weakens the trust posture, so it is security-critical and a
    // lower-trust scope may only tighten it.
    "extras.trust.unsigned",
    "extras.trust.require-signature",
    // EG0: granting a network domain WIDENS egress (the agent may request a
    // host at runtime via the egress broker), so `[network] allow-dynamic-domains`
    // is security-critical and obeys the monotonic policy floor — a lower-trust
    // scope (repo/repo-user) may turn it OFF (narrow) but may not self-grant the
    // dynamic-domain capability above the user/org floor. See
    // `specs/Public/Sandboxing/Egress-Broker.md`.
    "network.allow-dynamic-domains",
];

/// Whether the winning scope is an untrusted workspace scope (repo/repo-user)
/// for a security-critical key. Such a scope may only *narrow* a
/// security-critical value; a relaxation is ignored/clamped.
fn is_untrusted_scope(scope: config_core::Scope) -> bool {
    matches!(
        scope,
        config_core::Scope::Repo | config_core::Scope::RepoUser
    )
}

/// `ah config --explain-security`: print, for every security-critical key, the
/// requested value, the scope that requested it, whether that scope is permitted
/// to set it, and the effective constrained value — and, for the `[branch]`
/// lifecycle hooks, whether consent was granted. See Configuration.md.
pub async fn explain_security(repo: Option<String>, config_file: Option<&str>) -> Result<()> {
    let resolved = crate::config::load_config(repo.as_deref(), config_file, None)?;
    let json = &resolved.resolved_json;
    let prov = &resolved.provenance;

    // Open the local consent store once (best-effort — a missing DB just means
    // "no persisted consent").
    let db = ah_local_db::Database::open_default().await.ok();

    println!("Security-critical configuration (effective after the monotonic policy floor):");
    println!();

    for key in SECURITY_CRITICAL_KEYS {
        let requested = get_nested_json(json, key);
        let winner = prov.winner.get(*key).copied();
        let enforced = prov.enforced.contains(*key);

        println!("{key}:");
        match requested {
            Some(value) => println!("  effective value: {value}"),
            None => {
                println!("  effective value: (unset)");
                println!();
                continue;
            }
        }
        match winner {
            Some(scope) => {
                println!("  introducing scope: {}", format_scope(scope));
                let permitted = !is_untrusted_scope(scope);
                if permitted {
                    println!("  scope permitted to set it: yes");
                } else {
                    println!(
                        "  scope permitted to set it: UNTRUSTED (repo/repo-user may only narrow; a relaxation is clamped)"
                    );
                }
            }
            None => println!("  introducing scope: (default)"),
        }
        if enforced {
            println!("  status: ENFORCED (cannot be overridden by lower scopes)");
        }

        // Branch lifecycle hooks additionally report consent state.
        if *key == "branch.pre-create" || *key == "branch.post-create" {
            let scope_is_untrusted = winner.is_some_and(is_untrusted_scope);
            if !scope_is_untrusted {
                println!("  consent: trusted scope — runs without consent");
            } else if let (Some(db), Some(value)) = (db.as_ref(), requested) {
                let scope_tag = format_scope(winner.expect("winner present"));
                match branch_hook_consented(db, key, value, scope_tag).await {
                    Ok(true) => println!("  consent: GRANTED (persisted for this command text)"),
                    Ok(false) => println!(
                        "  consent: NOT GRANTED — hook is refused (fail-closed) until consented"
                    ),
                    Err(_) => println!("  consent: unknown (consent store unavailable)"),
                }
            } else {
                println!("  consent: unknown (consent store unavailable)");
            }
        }
        println!();
    }
    Ok(())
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
        config_core::Scope::System => "system",
        config_core::Scope::DbOrgTeam => "db-org-team",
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
    use serial_test::serial;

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
    #[serial]
    async fn config_set_rendezvous_url_writes_user_config() -> Result<()> {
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
    #[serial]
    async fn config_set_rejects_invalid_rendezvous_url() -> Result<()> {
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
}
